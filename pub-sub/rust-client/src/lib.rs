#[cfg(feature = "symmetric")]
mod client_symmetric;
#[cfg(feature = "canonical")]
mod client_wasm;
#[cfg(feature = "symmetric")]
use client_symmetric as client;
#[cfg(feature = "canonical")]
use client_wasm as client;

pub use client::test::shm::exchange::{
    Address, AttachOptions, BlockLayout, Error, Lease, MemoryArea, MemoryBlock, Overflow, Returned,
};
pub use client::test::shm::pub_sub::{Publisher, Subscriber};

/// flat (position independent) data types, the contents of a typed [`Block`]
pub use flat;
mod typed;
#[doc(hidden)]
pub use typed::Call;
pub use typed::{
    Block, Borrowed, Buffer, CallError, Future, Input, Output, Owned, Pool, Reply, Stream, Topic,
};
