//! A block moves to a different component: what does the new owner see of previous contents, and what
//! can the former owner still do? (`make run-handover`)
//!
//! - `--handover=trust` doesn't clear the memory, so the first check fails
//! - `--detach=keep` without `--lease=protect` relies on correct components, so the last one fails
use test::handover::peer;
use wasm_shm::{Address, AttachOptions, MemoryArea, MemoryBlock};

wit_bindgen::generate!({
    path: "../wit",
    world: "caller",
    with: { "test:shm/exchange": wasm_shm },
});

const SECRET: u8 = 42;
/// more than a page, and not a multiple of it
const SIZE: u32 = 10_000;

fn attach(block: &MemoryBlock) -> *mut u8 {
    block.attach(AttachOptions::WRITE).unwrap().addr.take_handle() as *mut u8
}

/// write to all bytes, returns the address, which must not be used any more
fn fill(block: &MemoryBlock, value: u8, valid: u32) -> *mut u8 {
    let data = attach(block);
    unsafe { data.write_bytes(value, SIZE as usize) };
    block.detach(valid);
    data
}

fn bytes(block: &MemoryBlock) -> Vec<u8> {
    let data = attach(block);
    let result = unsafe { std::slice::from_raw_parts(data, SIZE as usize) }.to_vec();
    block.detach(block.layout().valid);
    result
}

fn main() {
    let size = MemoryBlock::optimum_size(2, SIZE);
    let area = vec![0u8; size as usize].leak();
    let addr = unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) };
    MemoryBlock::add_storage(MemoryArea { addr, size }).unwrap();

    // an empty block, as for the result of a function
    let block = MemoryBlock::new(SIZE);
    fill(&block, SECRET, SIZE);
    block.clear().unwrap();
    let (block, count) = peer::count(block);
    assert_eq!(count, 0, "the callee sees previous contents");
    println!("ok: the callee gets empty memory");

    // the other direction
    let block = peer::fill(block, SECRET, SIZE);
    block.clear().unwrap();
    assert!(bytes(&block).iter().all(|v| *v == 0), "the caller sees previous contents");
    println!("ok: the caller gets empty memory");

    // hand over the contents
    fill(&block, SECRET, SIZE);
    let (block, count) = peer::count(block);
    assert_eq!(count, SIZE);
    // and only the valid part of them
    fill(&block, SECRET, 12);
    let (block, count) = peer::count(block);
    assert_eq!(count, 12);
    let block = peer::fill(block, SECRET, 12);
    let data = bytes(&block);
    assert!(data[..12].iter().all(|v| *v == SECRET) && data[12..].iter().all(|v| *v == 0));
    println!("ok: the new owner gets the valid bytes, and nothing else");

    // a lease of the contents prevents the new owner from writing
    let lease = block.lease().unwrap();
    assert!(block.clear().is_err());
    drop(lease);
    block.clear().unwrap();

    // a former owner can't change the block any more
    let stale = fill(&block, SECRET, SIZE);
    let block = peer::fill(block, 1, SIZE);
    // volatile, because the compiler doesn't expect this memory to change
    (0..SIZE as usize).for_each(|i| unsafe { stale.add(i).write_volatile(SECRET) });
    let mut copy = vec![0u8; SIZE as usize];
    let addr = unsafe { Address::from_handle(copy.as_mut_ptr() as usize as _) };
    block.read(MemoryArea { addr, size: SIZE }).unwrap();
    assert!(copy.iter().all(|v| *v == 1), "the former owner has changed the contents");
    println!("ok: the former owner can't write to the block");
    println!("handover example passed");
}
