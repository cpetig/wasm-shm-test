//! The other component, see ../main
use exports::test::handover::peer::Guest;
use std::sync::Once;
use wasm_shm::{Address, AttachOptions, MemoryArea, MemoryBlock};

wit_bindgen::generate!({
    path: "../wit",
    world: "callee",
    with: { "test:shm/exchange": wasm_shm },
});

struct Peer;

/// attach all of it for writing, returns the previous number of valid bytes
fn attach(block: &MemoryBlock) -> (&mut [u8], u32) {
    static STORAGE: Once = Once::new();
    STORAGE.call_once(|| {
        let size = MemoryBlock::optimum_size(1, 1 << 16);
        let area = vec![0u8; size as usize].leak();
        let addr = unsafe { Address::from_handle(area.as_mut_ptr() as usize as _) };
        MemoryBlock::add_storage(MemoryArea { addr, size }).unwrap();
    });
    let valid = block.layout().valid;
    let area = block.attach(AttachOptions::WRITE).unwrap();
    let data = area.addr.take_handle() as *mut u8;
    let data = unsafe { std::slice::from_raw_parts_mut(data, area.size as usize) };
    (data, valid)
}

impl Guest for Peer {
    fn fill(block: MemoryBlock, value: u8, valid: u32) -> MemoryBlock {
        attach(&block).0.fill(value);
        block.detach(valid);
        block
    }

    fn count(block: MemoryBlock) -> (MemoryBlock, u32) {
        let (data, valid) = attach(&block);
        let count = data.iter().filter(|v| **v != 0).count();
        block.detach(valid);
        (block, count as u32)
    }
}

export!(Peer);
