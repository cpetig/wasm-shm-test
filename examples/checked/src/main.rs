//! The host checks the contents of a block when the writer detaches it (`detach-checked`), so a
//! faulty producer can't publish invalid data, and the receiver doesn't have to check it again.
//! Runs on wasm (`make run-checked`) and natively (`make run-native`).
use flat::{Assign, Checker, Fill, Flat};
use wasm_shm::{
    Address, AttachOptions, Block, Buffer, CallError, Error, Lease, MemoryArea, MemoryBlock,
};

const PAGE: u32 = 4096;
type Text = flat::String<u32>;
type Texts = flat::Vec<Text, u32>;

fn schema<T: Flat>() -> Vec<u8> {
    let mut bytes = Vec::new();
    T::schema(&mut bytes);
    bytes
}

fn attach(block: &MemoryBlock, options: AttachOptions) -> *mut u8 {
    block.attach(options).unwrap().addr.take_handle() as *mut u8
}

fn attach_lease(lease: &Lease) -> *const u8 {
    lease.attach().unwrap().addr.take_handle() as *const u8
}

/// a string of 4 bytes, returns the address of its text, which must not be used any more
fn produce(block: &MemoryBlock, offset: u32, text: &[u8; 4]) -> (*mut u8, Result<(), Error>) {
    let addr = attach(block, AttachOptions::WRITE);
    for (i, word) in [offset, 4].into_iter().enumerate() {
        unsafe { addr.cast::<u32>().add(i).write_volatile(word) };
    }
    unsafe { addr.add(8).cast::<[u8; 4]>().write_volatile(*text) };
    let stale = addr.wrapping_add(8);
    (stale, block.detach_checked(12, &schema::<Text>()))
}

fn main() {
    let size = MemoryBlock::optimum_size(4, 2 * PAGE);
    if size > 0 {
        let area = vec![0u8; size as usize].leak();
        let addr = unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) };
        MemoryBlock::add_storage(MemoryArea { addr, size }).unwrap();
    }

    // the typed interface of Rust, C++ and C does this automatically
    let mut buffer = Buffer::new(PAGE);
    let block: Block<Texts> = buffer
        .fill(|mut w: flat::Creator<'_, Texts>| {
            w.allocate(2)?;
            w.push(|w| w.set("checked"))?;
            w.push(|w| w.set("once"))?;
            w.finish()
        })
        .unwrap();
    let lease = block.as_lease();
    assert!(lease.is_checked(&schema::<Texts>()));
    assert!(lease.clone().is_checked(&schema::<Texts>()));
    let same = lease.create_partition(0, lease.layout().size).unwrap();
    assert!(same.is_checked(&schema::<Texts>()));
    assert!(!lease.is_checked(&schema::<Text>()));
    println!("ok: the host knows that this is a list of strings, also when it is forwarded");

    // a faulty producer
    let block = MemoryBlock::new(PAGE);
    let (_, valid) = produce(&block, 8, b"good");
    valid.unwrap();
    assert!(block.is_checked(&schema::<Text>()));
    for (what, offset, text) in [
        ("outside of the block", 9, b"good"),
        ("overlapping the string itself", 4, b"good"),
        ("not UTF-8", 8, b"\xff\xff\xff\xff"),
    ] {
        let (_, result) = produce(&block, offset, text);
        assert!(matches!(result, Err(Error::Invalid)), "{what}");
        assert!(matches!(block.lease(), Err(Error::Empty)), "{what}");
        assert!(!block.is_checked(&schema::<Text>()), "{what}");
        println!("ok: can't publish a string {what}");
    }

    // a producer which doesn't ask for a check: the receiver has to do it
    let addr = attach(&block, AttachOptions::WRITE);
    unsafe { addr.cast::<[u32; 2]>().write_volatile([100_000, 4]) };
    block.detach(8);
    let lease = block.lease().unwrap();
    assert!(!lease.is_checked(&schema::<Text>()));
    let received = Block::<Text>::from_lease(lease);
    assert!(matches!(received.read(|_| ()), Err(CallError::Invalid)));
    drop(received);
    println!("ok: the receiver checks unchecked data");

    // only a writer can ask for it
    produce(&block, 8, b"good").1.unwrap();
    attach(&block, AttachOptions::empty());
    let result = block.detach_checked(0, &schema::<Text>());
    assert!(matches!(result, Err(Error::ReadOnly)));
    assert!(block.is_checked(&schema::<Text>()));
    println!("ok: reading doesn't change the result");

    // writing to a part of the block makes it unknown again
    let part = |start| block.create_partition(start, 8).unwrap();
    let (behind, inside) = (part(16), part(8));
    attach(&behind, AttachOptions::WRITE);
    behind.detach(8);
    assert!(block.is_checked(&schema::<Text>()));
    attach(&inside, AttachOptions::WRITE);
    inside.detach(8);
    assert!(!block.is_checked(&schema::<Text>()));
    drop((behind, inside));
    println!("ok: writing through a partition invalidates the result");

    // A block used again contains an older message. Natively everybody can access all of the
    // memory anyway, so only the host of wasm components clears it.
    let secret = || {
        let addr = attach(&block, AttachOptions::WRITE);
        unsafe { addr.write_bytes(b'S', PAGE as usize) };
        block.detach(PAGE);
    };
    // the bytes of the whole page which somebody else can see
    let visible = || {
        let lease = block.lease().unwrap();
        let addr = attach_lease(&lease);
        let page = unsafe { std::slice::from_raw_parts(addr, PAGE as usize) }.to_vec();
        lease.detach();
        page
    };
    if cfg!(target_arch = "wasm32") {
        secret();
        attach(&block, AttachOptions::WRITE);
        block.detach(12);
        let page = visible();
        assert!(page[..12].iter().all(|b| *b == b'S'));
        assert!(page[12..].iter().all(|b| *b == 0), "old data behind");

        // record { u8, u32 }, and room behind it which the producer declares as valid
        secret();
        let addr = attach(&block, AttachOptions::WRITE);
        unsafe {
            addr.write_volatile(1);
            addr.add(4).cast::<u32>().write_volatile(2);
        }
        block.detach_checked(100, &[0x72, 2, 0x7d, 0x79]).unwrap();
        let page = visible();
        assert_eq!(page[..8], [1, 0, 0, 0, 2, 0, 0, 0], "old data in padding");
        assert!(page[8..].iter().all(|b| *b == 0), "old data behind");
    }
    println!("ok: old data isn't visible to others");

    // Natively everything is part of the same process, so only correct code can be trusted.
    // In wasm this needs `--detach=strict` or `--lease=protect`.
    if cfg!(target_arch = "wasm32") {
        let (stale, valid) = produce(&block, 8, b"good");
        valid.unwrap();
        // between the check and publishing
        unsafe { stale.write_volatile(0xff) };
        let lease = block.lease().unwrap();
        unsafe { stale.write_volatile(0xff) };
        assert!(lease.is_checked(&schema::<Text>()));
        let data = attach_lease(&lease);
        let contents = unsafe { std::slice::from_raw_parts(data, 12) };
        assert!(
            Checker::check::<Text>(contents).is_ok(),
            "checked data has changed"
        );
        lease.detach();
    }
    println!("ok: checked data can't change any more");
    println!("checked example passed");
}
