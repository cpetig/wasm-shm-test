use exports::test::bench::{plain, raw, shared};
use wasm_shm::{flat, AttachOptions, Block, Buffer, CallError, Input, MemoryBlock, Output, Reply};

wit_bindgen::generate!({
    path: "../wit",
    world: "callee",
    shared_memory: ["test:bench/shared"],
    with: { "test:shm/exchange": wasm_shm },
});

struct Callee;

impl plain::Guest for Callee {
    fn sum(values: Vec<u64>) -> u64 {
        values.iter().fold(0, |a, b| a.wrapping_add(*b))
    }
    fn lengths(names: Vec<String>) -> u32 {
        names.iter().map(|n| n.len() as u32).sum()
    }
    fn numbers(count: u32) -> Vec<u64> {
        vec![3; count as usize]
    }
}

type Numbers = flat::Vec<u64, u32>;

struct Table(Block<Numbers>);

impl shared::GuestTable for Table {
    fn new(count: u32) -> Self {
        let mut buffer = Buffer::new(8 * count + 8);
        let block = buffer.fill(|w| w.fill_slice(count as usize, |v| v.fill(3)));
        Self(block.unwrap())
    }
    fn numbers(&self) -> Block<Numbers> {
        self.0.clone()
    }
}

impl raw::Guest for Callee {
    fn touch(block: MemoryBlock) -> MemoryBlock {
        // there is storage for it, because `numbers` got a buffer of the same size
        block.attach(AttachOptions::WRITE).unwrap().addr.take_handle();
        block.detach(0);
        block
    }
}

impl shared::Guest for Callee {
    type Table = Table;

    fn numbers(count: u32, result: Output<Numbers>) -> Result<Reply<Numbers>, CallError> {
        result.fill(|w| w.fill_slice(count as usize, |v| v.fill(3)))
    }
    fn sum(values: Input<'_, Numbers>) -> u64 {
        let values = values.view().as_slice().expect("aligned");
        values.iter().fold(0, |a, b| a.wrapping_add(*b))
    }
    fn lengths(names: Input<'_, flat::Vec<flat::String<u32>, u32>>) -> u32 {
        // includes checking for valid UTF-8, as the canonical ABI does
        names.view().iter().map(|n| n.as_str().len() as u32).sum()
    }
}

export!(Callee);
