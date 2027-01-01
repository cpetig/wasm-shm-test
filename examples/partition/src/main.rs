//! Ownership of memory: sub-partitions of blocks (`create-partition`) and leases, as assertions.
//! Runs on wasm (`make run-partition`) and natively (`make run-native`).
use wasm_shm::{Address, AttachOptions, Error, Lease, MemoryArea, MemoryBlock};

const PAGE: u32 = 4096;
const READ: AttachOptions = AttachOptions::empty();
const WRITE: AttachOptions = AttachOptions::WRITE;

/// address of an attached area as a pointer into our linear memory
fn ptr(area: MemoryArea) -> *mut u8 {
    area.addr.take_handle() as *mut u8
}

/// attach for writing, returns the address
fn writing(block: &MemoryBlock) -> *mut u8 {
    ptr(block.attach(WRITE).unwrap())
}

/// attach for writing and detach, without changing the bytes
fn publish(block: &MemoryBlock, valid: u32) {
    writing(block);
    block.detach(valid);
}

fn dest(copy: &mut [u8]) -> MemoryArea {
    MemoryArea {
        addr: unsafe { Address::from_handle(copy.as_mut_ptr() as usize as _) },
        size: copy.len() as u32,
    }
}

fn copy(lease: &Lease) -> Vec<u8> {
    let mut copy = vec![0u8; lease.layout().valid as usize];
    lease.read(dest(&mut copy)).unwrap();
    copy
}

/// every access of this block is refused
fn is_busy(block: &MemoryBlock) -> bool {
    let results = [
        block.attach(WRITE).map(|_| ()),
        block.attach(READ).map(|_| ()),
        block.lease().map(|_| ()),
        block.read(dest(&mut [0u8; 4 * PAGE as usize])),
        block.clear(),
    ];
    let busy = results.iter().filter(|r| matches!(r, Err(Error::Busy)));
    busy.count() == results.len()
}

fn main() {
    // On wasm the host maps blocks into memory we donate beforehand, this is not needed
    // natively (the size is 0 there). Room for up to 3 simultaneous attachments of the
    // whole block.
    let size = 4 * PAGE;
    let storage = MemoryBlock::optimum_size(3, size) as usize;
    if storage > 0 {
        let area = vec![0u8; storage].leak();
        MemoryBlock::add_storage(dest(area)).unwrap();
    }

    let block = MemoryBlock::new(size);

    // --- creating partitions: overlap, range
    let p1 = block.create_partition(0, PAGE).unwrap();
    let p2 = block.create_partition(PAGE, PAGE).unwrap();
    println!(
        "ok: partitions p1 = [0, {PAGE}) and p2 = [{PAGE}, {})",
        2 * PAGE
    );
    // partitions of one block must not overlap while they live
    assert!(matches!(
        block.create_partition(2048, PAGE),
        Err(Error::Overlap)
    ));
    println!("ok: [2048, 6144) overlaps p1 and p2 -> overlap");
    for (start, size) in [(16000, 1000), (0, 0), (u32::MAX, 2)] {
        let result = block.create_partition(start, size);
        assert!(matches!(result, Err(Error::OutOfRange)));
    }
    println!("ok: [16000, 1000) exceeds the block, and size 0 -> out-of-range");

    // --- exclusive: a partition takes the whole block away from its owner
    assert!(is_busy(&block));
    let nested = p2.create_partition(0, 100).unwrap();
    assert!(is_busy(&p2));
    drop(nested);
    publish(&p2, 1);
    println!("ok: the parent is busy while it has partitions, also if it is a partition itself");

    // --- write exclusive, read shared, and only valid bytes
    assert!(matches!(p1.attach(READ), Err(Error::Empty)));
    assert!(matches!(p1.lease(), Err(Error::Empty)));
    assert!(matches!(p1.read(dest(&mut [0u8; 8])), Err(Error::Empty)));
    let area = p1.attach(WRITE).unwrap();
    assert_eq!(area.size, PAGE);
    let pattern: Vec<u8> = (0..200).map(|i| (i * 7 + 1) as u8).collect();
    unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), ptr(area), pattern.len()) };
    assert!(is_busy(&p1));
    p1.detach(pattern.len() as u32);
    let area = p1.attach(READ).unwrap();
    assert_eq!(area.size as usize, pattern.len());
    let contents = unsafe { std::slice::from_raw_parts(ptr(area), pattern.len()) };
    assert_eq!(contents, &pattern[..]);
    // readers share
    ptr(p1.attach(READ).unwrap());
    assert!(matches!(p1.attach(WRITE), Err(Error::Busy)));
    p1.detach(0);
    assert!(matches!(p1.attach(WRITE), Err(Error::Busy)));
    p1.detach(0);
    println!("ok: after detach(n) n bytes are readable, readers share, a writer is busy");

    // --- a partition at an unaligned offset, independent of the others
    let off = 3 * PAGE + 100;
    let p4 = block.create_partition(off, 1000).unwrap();
    assert_eq!((p4.layout().size, p4.layout().alignment), (1000, 4));
    let (first, fourth) = (writing(&p1), writing(&p4));
    unsafe {
        first.write(0x42);
        fourth.write(0xA5);
        fourth.add(999).write(0x5A);
    }
    p1.detach(200);
    p4.detach(1000);
    println!("ok: partitions are written at the same time");

    // --- copy instead of attach
    let mut contents = vec![0u8; 1000];
    let small = dest(&mut contents[..999]);
    assert!(matches!(p4.read(small), Err(Error::WrongSize)));
    p4.read(dest(&mut contents)).unwrap();
    assert_eq!((contents[0], contents[999]), (0xA5, 0x5A));
    println!("ok: read copies the valid bytes");

    // --- a lease publishes the valid bytes: nobody can write until it is dropped
    writing(&p1);
    assert!(matches!(p1.lease(), Err(Error::Busy)));
    p1.detach(10);
    assert_eq!((p1.layout().size, p1.layout().valid), (PAGE, 10));
    let lease = p1.lease().unwrap();
    assert_eq!((lease.layout().size, lease.layout().valid), (10, 10));
    assert!(matches!(p1.attach(WRITE), Err(Error::Busy)));
    assert!(matches!(p1.clear(), Err(Error::Busy)));
    assert!(matches!(p1.create_partition(0, 1), Err(Error::Busy)));
    // the owner can still read it
    ptr(p1.attach(READ).unwrap());
    p1.detach(0);
    let area = lease.attach().unwrap();
    assert_eq!(area.size, 10);
    assert_eq!(unsafe { ptr(area).read() }, 0x42);
    lease.detach();
    println!("ok: lease of p1, which is busy for writers");

    // --- parts of a lease can overlap, and everything derived from it keeps the lock
    let all = copy(&lease);
    let (front, back) = (
        lease.clone().create_partition(0, 7).unwrap(),
        lease.create_partition(3, 7).unwrap(),
    );
    assert_eq!(
        (copy(&front), copy(&back)),
        (all[..7].into(), all[3..].into())
    );
    assert!(matches!(
        lease.create_partition(3, 8),
        Err(Error::OutOfRange)
    ));
    assert!(matches!(
        lease.create_partition(3, 0),
        Err(Error::OutOfRange)
    ));
    drop((lease, front));
    assert!(matches!(p1.attach(WRITE), Err(Error::Busy)));
    // the owner can wait for it
    let order = wit_bindgen::block_on(async {
        let order = std::cell::RefCell::new(Vec::new());
        futures::join!(
            async {
                p1.released().await;
                order.borrow_mut().push("released");
            },
            async {
                order.borrow_mut().push("drop");
                drop(back);
            }
        );
        p1.released().await; // returns immediately
        order.into_inner()
    });
    assert_eq!(order, ["drop", "released"]);
    publish(&p1, 10);
    println!("ok: writable again after the last handle derived from the lease was dropped");

    // --- an empty block, for example to hand it over
    p1.clear().unwrap();
    assert_eq!(p1.layout().valid, 0);
    assert!(matches!(p1.attach(READ), Err(Error::Empty)));
    publish(&p1, 1);
    println!("ok: clear forgets the contents");

    // --- a range is free again when nothing of its partition is left
    let lease = p1.lease().unwrap();
    drop(p1);
    assert!(matches!(block.create_partition(0, 1), Err(Error::Overlap)));
    assert_eq!(copy(&lease), [0x42]);
    drop(lease);
    let again = block.create_partition(0, PAGE).unwrap();
    println!("ok: [0, {PAGE}) is free after p1 and its lease were dropped");

    // --- the owner of the whole block gets everything back
    drop((again, p2, p4));
    wit_bindgen::block_on(block.released());
    let base = writing(&block);
    unsafe {
        assert_eq!(base.read(), 0x42);
        assert_eq!(base.add(off as usize).read(), 0xA5);
        assert_eq!(base.add(off as usize + 999).read(), 0x5A);
    }
    block.detach(size);
    println!("ok: the bytes written through p4 are visible in the parent at {off}");

    // --- a partition of a block with contents, this outlives its parent
    let last = block.create_partition(off, size - off).unwrap();
    assert_eq!(last.layout().valid, size - off);
    drop(block);
    let area = last.attach(READ).unwrap();
    assert_eq!(unsafe { ptr(area).read() }, 0xA5);
    last.detach(0);
    println!("ok: partition with contents outlives the parent handle");

    println!("partition example passed");
}
