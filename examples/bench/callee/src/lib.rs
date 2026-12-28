use exports::test::bench::{plain, shared};
use wasm_shm::{flat, Input};

wit_bindgen::generate!({
    path: "../wit",
    world: "callee",
    shared_memory: ["test:bench/shared"],
});

struct Callee;

impl plain::Guest for Callee {
    fn sum(values: Vec<u64>) -> u64 {
        values.iter().fold(0, |a, b| a.wrapping_add(*b))
    }
    fn lengths(names: Vec<String>) -> u32 {
        names.iter().map(|n| n.len() as u32).sum()
    }
}

impl shared::Guest for Callee {
    fn sum(values: Input<'_, flat::Vec<u64, u32>>) -> u64 {
        let values = values.view().as_slice().expect("aligned");
        values.iter().fold(0, |a, b| a.wrapping_add(*b))
    }
    fn lengths(names: Input<'_, flat::Vec<flat::String<u32>, u32>>) -> u32 {
        // includes checking for valid UTF-8, as the canonical ABI does
        names.view().iter().map(|n| n.as_str().len() as u32).sum()
    }
}

export!(Callee);
