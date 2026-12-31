#[cfg(feature = "symmetric")]
mod client_symmetric;
#[cfg(feature = "canonical")]
mod client_wasm;
#[cfg(feature = "symmetric")]
use client_symmetric as client;
#[cfg(feature = "canonical")]
use client_wasm as client;

pub use client::test::shm::exchange::{
    Address, AttachOptions, BlockLayout, Error, MemoryArea, MemoryBlock, Returned,
};
pub use client::test::shm::pub_sub::{Publisher, Subscriber};

/// flat (position independent) data types, the contents of a typed [`Block`]
pub use flat;
mod typed;
pub use typed::{Block, Buffer, CallError, Future, Input, Output, ReadGuard, Reply, Stream, Topic};
