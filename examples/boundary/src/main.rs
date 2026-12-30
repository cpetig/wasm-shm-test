//! A faulty producer writes to a buffer after publishing it, the contents of the lease must not
//! change. This holds with `--detach=strict`, or with `--lease=protect` in every mode
//! (`make run-boundary`). It fails with `--detach=keep` alone, which relies on correct producers.
use wasm_shm::{Address, AttachOptions, MemoryArea, MemoryBlock};

const PAGE: u32 = 4096;
const GOOD: u8 = 1;
const BAD: u8 = 9;

fn attach(block: &MemoryBlock, options: AttachOptions) -> *mut u8 {
    block.attach(options).unwrap().addr.take_handle() as *mut u8
}

/// volatile, because the compiler doesn't expect this memory to change
fn write(to: *mut u8, value: u8, count: u32) {
    (0..count as usize).for_each(|i| unsafe { to.add(i).write_volatile(value) });
}

/// fill the block, returns the address, which must not be used any more
fn produce(block: &MemoryBlock, count: u32) -> *mut u8 {
    let stale = attach(block, AttachOptions::WRITE);
    write(stale, GOOD, count);
    block.detach(count);
    stale
}

/// what a receiver sees, attached and copied
fn check(lease: &MemoryBlock, count: u32, what: &str) {
    let data = attach(lease, AttachOptions::empty());
    let good = (0..count as usize).all(|i| unsafe { data.add(i).read_volatile() } == GOOD);
    lease.detach(0);
    let mut copy = vec![0u8; count as usize];
    let addr = unsafe { Address::from_handle(copy.as_mut_ptr() as usize as _) };
    lease.read(MemoryArea { addr, size: count }).unwrap();
    assert!(good && copy.iter().all(|v| *v == GOOD), "{what}: published data has changed");
    println!("ok: {what}");
}

fn main() {
    let size = MemoryBlock::optimum_size(4, 2 * PAGE);
    let area = vec![0u8; size as usize].leak();
    let addr = unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) };
    MemoryBlock::add_storage(MemoryArea { addr, size }).unwrap();

    // twice, the buffer can be used again after the lease is gone
    let block = MemoryBlock::new(PAGE);
    for round in 1..=2 {
        let stale = produce(&block, PAGE);
        let lease = block.lease().unwrap();
        write(stale, BAD, PAGE);
        check(&lease, PAGE, &format!("write after publishing, round {round}"));
    }

    // two partitions in the same page: the mapping of one reaches the other
    let block = MemoryBlock::new(PAGE);
    let half = PAGE / 2;
    let part = |start| block.create_partition(start, half, AttachOptions::WRITE).unwrap();
    let (first, second) = (part(0), part(half));
    produce(&first, half);
    let lease = first.lease().unwrap();
    let stale = produce(&second, half);
    write(stale.wrapping_sub(half as usize), BAD, half);
    check(&lease, half, "write through a neighbor attached after publishing");
    drop(lease);

    // the same, but the neighbor is attached while the data is published
    let stale = attach(&second, AttachOptions::WRITE);
    produce(&first, half);
    let lease = first.lease().unwrap();
    second.detach(half);
    write(stale.wrapping_sub(half as usize), BAD, half);
    check(&lease, half, "write through a neighbor attached while publishing");

    // The producer still reads its buffer, perhaps using the old mapping. Writing there traps,
    // so this has to be the last test.
    if cfg!(feature = "trap") {
        let block = MemoryBlock::new(PAGE);
        produce(&block, PAGE);
        let reading = attach(&block, AttachOptions::empty());
        let lease = block.lease().unwrap();
        println!("the next write has to trap");
        write(reading, BAD, PAGE);
        check(&lease, PAGE, "write through a read attachment");
        println!("error: it didn't trap");
    }
    println!("boundary example passed");
}
