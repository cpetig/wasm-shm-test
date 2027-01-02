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

// `Address` is a resource only to get its size right, the handle is the address itself. This is correct for wasm32
// and the symmetric ABI, but handles are still 32 bits wide with a 64 bit memory.
#[cfg(target_family = "wasm")]
const _: () = assert!(
    size_of::<Address>() >= size_of::<*const u8>(),
    "shared memory doesn't support wasm64: a handle can't contain an address"
);

/// flat (position independent) data types, the contents of a typed [`Block`]
pub use flat;
mod typed;
#[doc(hidden)]
pub use typed::Call;
pub use typed::{
    Block, Borrowed, Buffer, CallError, Future, Input, Output, Owned, Pool, Reply, Stream, Topic,
};
