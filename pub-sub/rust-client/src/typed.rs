//! Memory blocks with typed (flat) contents.
//!
//! This is the runtime part of the `shared_memory` option of wit-bindgen. The caller of a
//! function creates arguments with [`Buffer::fill`], lends a [`Buffer`] for the result and looks
//! at it with [`Block::read`]. The implementation of a function gets each argument as [`Input`]
//! and an [`Output`] to create the [`Reply`].
//!
//! The storage always belongs to whoever created the [`Buffer`]. A [`Block`] only leases it for
//! reading: the contents can't change while a `Block` exists, and the owner can write to the
//! buffer again once all of them are dropped.
//!
//! A `stream<T>` in WIT becomes a [`Stream`] of blocks. A [`Topic`] creates such streams and sends
//! the same block to all of them.
use crate::{Address, AttachOptions, Error, MemoryArea, MemoryBlock, Publisher, Returned};
use flat::{Checker, Creator, Flat, View};
use std::cell::OnceCell;
use std::marker::PhantomData;
use wit_bindgen::{FutureReader, StreamReader};

/// What can go wrong when passing data in shared memory
#[derive(Debug)]
pub enum CallError {
    /// The host couldn't attach, lease or read the block. `Error::Busy` for a [`Buffer`] means
    /// that a [`Block`] created from it is still in use.
    Attach(Error),
    /// the value couldn't be written
    Flat(flat::Error),
    /// the contents of the block are not a valid value of this type
    Invalid,
    /// the buffer is too small for the result and the callee didn't provide a larger one,
    /// this size would be sufficient
    Overflow(u32),
}

impl From<Error> for CallError {
    fn from(value: Error) -> Self {
        match value {
            Error::Invalid => CallError::Invalid,
            other => CallError::Attach(other),
        }
    }
}

impl From<flat::Error> for CallError {
    fn from(value: flat::Error) -> Self {
        CallError::Flat(value)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Attach(e) => write!(f, "accessing shared memory failed: {}", e.message()),
            CallError::Flat(e) => write!(f, "writing to shared memory failed: {e:?}"),
            CallError::Invalid => write!(f, "invalid data in shared memory"),
            CallError::Overflow(size) => write!(f, "the result needs a buffer of {size} bytes"),
        }
    }
}

impl std::error::Error for CallError {}

/// Attach and get the address as a pointer.
///
/// Storage is taken from what the component donated with [`MemoryBlock::add_storage`]. If this
/// isn't sufficient the linear memory grows, bypassing the allocator. The host reuses storage
/// after `detach`, so this ends once there is room for all simultaneous attachments.
fn attach(block: &MemoryBlock, options: AttachOptions) -> Result<(*mut u8, usize), Error> {
    let area = match block.attach(options) {
        Err(Error::NoStorage) => {
            grow_storage(block.minimum_size())?;
            block.attach(options)?
        }
        other => other?,
    };
    Ok((area.addr.take_handle() as *mut u8, area.size as usize))
}

#[cfg(target_arch = "wasm32")]
fn grow_storage(size: u32) -> Result<(), Error> {
    const WASM_PAGE: usize = 65536;
    let pages = (size as usize).div_ceil(WASM_PAGE);
    let previous = core::arch::wasm32::memory_grow::<0>(pages);
    if previous == usize::MAX {
        return Err(Error::NoStorage);
    }
    MemoryBlock::add_storage(MemoryArea {
        // Safety: an address is just a number
        addr: unsafe { Address::from_handle((previous * WASM_PAGE) as u32) },
        size: (pages * WASM_PAGE) as u32,
    })
}

// native blocks don't need storage
#[cfg(not(target_arch = "wasm32"))]
fn grow_storage(_size: u32) -> Result<(), Error> {
    let _ = MemoryBlock::add_storage as fn(MemoryArea) -> _;
    let _ = Address::from_handle as unsafe fn(_) -> _;
    Err(Error::NoStorage)
}

enum Contents<'a> {
    Attached(&'a [u8]),
    /// `u64` for the alignment, size in bytes
    Copied(Vec<u64>, usize),
}

impl Contents<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Contents::Attached(data) => data,
            // Safety: initialized, and `u8` has no alignment
            Contents::Copied(data, size) => unsafe {
                std::slice::from_raw_parts(data.as_ptr().cast(), *size)
            },
        }
    }
}

/// Read access to a block containing a `T`: either attached (until dropped) or a copy
pub struct ReadGuard<'a, T: Copy> {
    block: &'a MemoryBlock,
    contents: Contents<'a>,
    phantom: PhantomData<T>,
}

impl<'a, T: Flat> ReadGuard<'a, T> {
    /// Get access and make sure that the contents are valid, so that looking at them can't fail afterwards
    pub fn new(block: &'a MemoryBlock) -> Result<Self, CallError> {
        let layout = block.layout();
        // a copy of a less aligned partition would have a different alignment
        let contents = if layout.prefer_attach || layout.alignment < 8 {
            match Self::attach(block) {
                // the host limits the number of attached blocks, a copy doesn't count
                Err(Error::Busy) if layout.alignment >= 8 => Self::copy(block, layout.valid)?,
                other => other?,
            }
        } else {
            Self::copy(block, layout.valid)?
        };
        let guard = Self {
            block,
            contents,
            phantom: PhantomData,
        };
        // perhaps the host did this already, see `write`
        if block.is_checked(&schema::<T>()) {
            return Ok(guard);
        }
        match Checker::check::<T>(guard.contents.bytes()) {
            Ok(_) => Ok(guard),
            Err(_) => Err(CallError::Invalid),
        }
    }

    fn copy(block: &MemoryBlock, size: u32) -> Result<Contents<'a>, Error> {
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        block.read(MemoryArea {
            // Safety: an address is just a number
            addr: unsafe { Address::from_handle(buffer.as_mut_ptr() as usize as _) },
            size,
        })?;
        Ok(Contents::Copied(buffer, size as usize))
    }

    fn attach(block: &'a MemoryBlock) -> Result<Contents<'a>, Error> {
        let (addr, size) = attach(block, AttachOptions::SHARED)?;
        // Safety: the host mapped this area for us, all writers are excluded until we detach
        Ok(Contents::Attached(unsafe {
            std::slice::from_raw_parts(addr, size)
        }))
    }

    pub fn view(&self) -> View<'_, T> {
        View::new(self.contents.bytes())
    }
}

impl<T: Copy> Drop for ReadGuard<'_, T> {
    fn drop(&mut self) {
        if let Contents::Attached(_) = self.contents {
            // shared: nothing gets consumed
            self.block.detach(0);
        }
    }
}

/// The description of a type for the host
fn schema<T: Flat>() -> Vec<u8> {
    let mut bytes = Vec::new();
    T::schema(&mut bytes);
    bytes
}

/// detaches on drop, without any valid contents
struct WriteGuard<'a> {
    block: &'a MemoryBlock,
    addr: *mut u8,
    size: usize,
}

impl WriteGuard<'_> {
    /// The host checks the contents, so that the readers don't have to
    fn finish<T: Flat>(self, valid: u32) -> Result<(), Error> {
        let block = std::mem::ManuallyDrop::new(self).block;
        block.detach_checked(valid, &schema::<T>())
    }
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.block.detach(0);
    }
}

/// Write a value to the start of the block, `detach` remembers its size
fn write<T: Flat, F>(block: &MemoryBlock, f: F) -> Result<(), CallError>
where
    F: for<'a> FnOnce(Creator<'a, T>) -> Result<View<'a, T>, flat::Error>,
{
    let (addr, size) = attach(block, AttachOptions::WRITE | AttachOptions::SHARED)?;
    let guard = WriteGuard { block, addr, size };
    // Safety: the host mapped this area exclusively for us until we detach
    let view = f(Creator::new(unsafe {
        std::slice::from_raw_parts_mut(guard.addr, guard.size)
    }))?;
    // a safe function could return a view of something else
    if view.as_ptr() != guard.addr.cast_const() || view.len() > guard.size {
        return Err(flat::Error::InvalidValue.into());
    }
    let valid = view.len() as u32;
    Ok(guard.finish::<T>(valid)?)
}

/// Shared memory to write to
#[derive(Debug)]
pub struct Buffer(MemoryBlock);

impl Buffer {
    pub fn new(size: u32) -> Self {
        Self(MemoryBlock::new(size))
    }

    /// Write a value in place and publish it. This buffer can be used again as soon as the
    /// result (and all of its clones) is dropped, until then the error is `Error::Busy`.
    pub fn fill<T: Flat, F>(&mut self, f: F) -> Result<Block<T>, CallError>
    where
        F: for<'a> FnOnce(Creator<'a, T>) -> Result<View<'a, T>, flat::Error>,
    {
        write(&self.0, f)?;
        Ok(Block::from_memory_block(self.0.lease()?))
    }

    /// Wait until this buffer can be used again, see [`Buffer::fill`]
    pub async fn released(&self) {
        self.0.released().await
    }

    pub fn as_memory_block(&self) -> &MemoryBlock {
        &self.0
    }

    pub fn into_memory_block(self) -> MemoryBlock {
        self.0
    }

    /// Used by generated code: the result of a call which got this buffer
    #[doc(hidden)]
    pub fn receive<T: Copy>(&mut self, returned: Returned) -> Result<Block<T>, CallError> {
        match returned {
            // checks that the callee doesn't write any longer
            Returned::InPlace => Ok(Block::from_memory_block(self.0.lease()?)),
            Returned::Other(block) => Ok(Block::from_memory_block(block)),
            Returned::Overflow(size) => Err(CallError::Overflow(size)),
        }
    }
}

impl From<MemoryBlock> for Buffer {
    fn from(value: MemoryBlock) -> Self {
        Self(value)
    }
}

/// Read-only shared memory containing a `T`. Cloning it doesn't copy the contents.
pub struct Block<T: Copy> {
    block: MemoryBlock,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Block<T> {
    /// The contents are checked by [`Block::read`]
    pub fn from_memory_block(block: MemoryBlock) -> Self {
        Self {
            block,
            phantom: PhantomData,
        }
    }

    /// Look at the contents in place, after checking them
    pub fn read<R>(&self, f: impl FnOnce(View<'_, T>) -> R) -> Result<R, CallError>
    where
        T: Flat,
    {
        let guard = ReadGuard::new(&self.block)?;
        Ok(f(guard.view()))
    }

    pub fn as_memory_block(&self) -> &MemoryBlock {
        &self.block
    }

    pub fn into_memory_block(self) -> MemoryBlock {
        self.block
    }
}

impl<T: Copy> Clone for Block<T> {
    fn clone(&self) -> Self {
        Self::from_memory_block(self.block.clone())
    }
}

impl<T: Copy> std::fmt::Debug for Block<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Block").field(&self.block).finish()
    }
}

/// An argument of an exported function. Nothing is attached or copied before [`Input::view`].
pub struct Input<'a, T: Copy> {
    block: &'a MemoryBlock,
    guard: OnceCell<ReadGuard<'a, T>>,
}

impl<'a, T: Copy> Input<'a, T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn new(block: &'a MemoryBlock) -> Self {
        Self {
            block,
            guard: OnceCell::new(),
        }
    }

    /// Look at the contents, panics if [`Input::try_view`] fails. As with the canonical ABI, it is a
    /// bug of the caller to pass invalid data.
    pub fn view(&self) -> View<'_, T>
    where
        T: Flat,
    {
        self.try_view().expect("valid argument in shared memory")
    }

    /// Look at the contents, after checking them. Fails if the host can't provide access, or if
    /// the caller sent invalid data.
    pub fn try_view(&self) -> Result<View<'_, T>, CallError>
    where
        T: Flat,
    {
        let guard = match self.guard.get() {
            Some(guard) => guard,
            None => {
                let guard = ReadGuard::new(self.block)?;
                self.guard.get_or_init(|| guard)
            }
        };
        Ok(guard.view())
    }

    /// Keep the argument after the call, or pass it on, without copying the contents.
    /// The caller can't reuse its buffer before this block is dropped.
    pub fn to_block(&self) -> Block<T> {
        Block::from_memory_block(self.block.clone())
    }
}

/// Where an exported function creates its result: the buffer of the caller, which is lent
/// exclusively for the duration of the call.
pub struct Output<'a, T: Copy> {
    block: &'a MemoryBlock,
    phantom: PhantomData<fn() -> T>,
}

impl<'a, T: Copy> Output<'a, T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn new(block: &'a MemoryBlock) -> Self {
        Self {
            block,
            phantom: PhantomData,
        }
    }

    /// Size of the buffer
    pub fn capacity(&self) -> u32 {
        self.block.layout().size
    }

    /// Write the result in place. If the buffer of the caller is too small `f` is called again
    /// with larger ones, so it should only write the value and do nothing else.
    pub fn fill<F>(self, mut f: F) -> Result<Reply<T>, CallError>
    where
        T: Flat,
        F: for<'b> FnMut(Creator<'b, T>) -> Result<View<'b, T>, flat::Error>,
    {
        const TOO_SMALL: CallError = CallError::Flat(flat::Error::BufferTooSmall);
        match write(self.block, &mut f) {
            Err(CallError::Flat(flat::Error::BufferTooSmall)) => {}
            other => return other.map(|()| Reply(Returned::InPlace, PhantomData)),
        }
        let mut size = self.capacity().max(2048);
        loop {
            size = size.checked_mul(2).ok_or(TOO_SMALL)?;
            // only the lease remains, the storage is freed when the receiver drops it
            match Buffer::new(size).fill(&mut f) {
                Err(CallError::Flat(flat::Error::BufferTooSmall)) => {}
                other => return Ok(other?.into()),
            }
        }
    }

    /// Refuse to create the result, `required` is the size of a sufficient buffer
    pub fn overflow(self, required: u32) -> Reply<T> {
        Reply(Returned::Overflow(required), PhantomData)
    }

    /// Pass the buffer of the caller on to a different function
    pub fn as_buffer(&self) -> Buffer {
        Buffer(self.block.clone())
    }
}

/// The result of an exported function. Create it with [`Output::fill`], or from any [`Block`]
/// to forward existing data.
pub struct Reply<T: Copy>(Returned, PhantomData<fn() -> T>);

impl<T: Copy> Reply<T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn into_returned(self) -> Returned {
        self.0
    }
}

impl<T: Copy> From<Block<T>> for Reply<T> {
    fn from(value: Block<T>) -> Self {
        Self(Returned::Other(value.block), PhantomData)
    }
}

/// A `stream<T>` in shared memory: each element is a [`Block`], perhaps shared with other
/// subscribers of the same [`Topic`].
pub struct Stream<T: Copy> {
    reader: StreamReader<MemoryBlock>,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Stream<T> {
    /// Used by generated code, the contents are checked by [`Block::read`]
    pub fn new(reader: StreamReader<MemoryBlock>) -> Self {
        Self {
            reader,
            phantom: PhantomData,
        }
    }

    /// Wait for the next element, `None` after the end of the stream. The publisher can't reuse the
    /// memory before the block is dropped.
    pub async fn next(&mut self) -> Option<Block<T>> {
        self.reader.next().await.map(Block::from_memory_block)
    }

    pub fn into_inner(self) -> StreamReader<MemoryBlock> {
        self.reader
    }
}

impl<T: Copy> std::fmt::Debug for Stream<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream").finish_non_exhaustive()
    }
}

/// A `future<T>` in shared memory: the value is a [`Block`]
pub struct Future<T: Copy> {
    reader: FutureReader<MemoryBlock>,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Future<T> {
    /// Used by generated code, the contents are checked by [`Block::read`].
    ///
    /// To send a value create a future of a [`MemoryBlock`] with the generated `wit_future::new`,
    /// and write [`Block::into_memory_block`].
    pub fn new(reader: FutureReader<MemoryBlock>) -> Self {
        Self {
            reader,
            phantom: PhantomData,
        }
    }

    /// Wait for the value
    pub async fn get(self) -> Block<T> {
        Block::from_memory_block(self.reader.await)
    }

    pub fn into_inner(self) -> FutureReader<MemoryBlock> {
        self.reader
    }
}

impl<T: Copy> std::fmt::Debug for Future<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Future").finish_non_exhaustive()
    }
}

/// Publish values of type `T` to any number of subscribers, without copying them.
///
/// To offer it to other components define a function returning `stream<T>` in WIT, the
/// implementation returns [`Topic::subscribe`]. Dropping the topic ends all streams.
pub struct Topic<T: Copy> {
    publisher: Publisher,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Flat> Topic<T> {
    /// A pool of buffers with this size in bytes. It has to be larger than the number of messages
    /// which all subscribers together have received and still keep, otherwise [`Topic::publish`]
    /// waits for them. The rest is available for unread messages.
    pub fn new(buffers: u32, size: u32) -> Self {
        Self {
            publisher: Publisher::new(buffers, size),
            phantom: PhantomData,
        }
    }

    /// Only gets what is published from now on. Up to `queue` unread messages are kept for a slow
    /// subscriber, then the oldest one is lost for each new one. So 1 means: only the latest.
    /// More than `buffers - 1` isn't possible, see [`Topic::new`].
    pub fn subscribe(&self, queue: u32) -> Stream<T> {
        Stream::new(self.publisher.get_stream(queue))
    }

    /// Wait for a free buffer, write a value in place and send it to all subscribers.
    /// This doesn't wait for subscribers to read, see [`Topic::subscribe`].
    pub async fn publish<F>(&self, f: F) -> Result<(), CallError>
    where
        F: for<'a> FnOnce(Creator<'a, T>) -> Result<View<'a, T>, flat::Error>,
    {
        let block = self.publisher.allocate().await;
        write(&block, f)?;
        Ok(self.publisher.publish(block).await?)
    }

    /// Send existing data, for example from a different topic, without copying it
    pub async fn forward(&self, block: Block<T>) -> Result<(), CallError> {
        Ok(self.publisher.publish(block.block).await?)
    }
}
