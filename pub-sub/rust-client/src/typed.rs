//! Memory blocks with typed (flat) contents.
//!
//! This is the runtime part of the `shared_memory` option of wit-bindgen. There are two ways to pass a value:
//!
//! - A [`Block`] is a lease: shared read access, the contents can't change while it exists. This is
//!   used for arguments (create them with [`Buffer::fill`]) and for the elements of a [`Stream`] or [`Future`].
//!   The storage belongs to whoever created the [`Buffer`], who can write to it again once all
//!   leases are dropped.
//! - [`Owned`] hands over the storage together with the value, this is the result of a function. In
//!   exchange the caller hands over an empty [`Buffer`], so that nobody has to allocate memory for each call.
//!   As all buffers are equivalent, both sides can keep them in a [`Pool`].
//!
//! The implementation of a function gets each argument as [`Input`], and an [`Output`] to create the
//! [`Reply`].
//!
//! A method with the result `borrow<T>` in WIT lends a value which belongs to the resource, this is a
//! [`Borrowed`] for the caller.
//!
//! A `stream<T>` in WIT becomes a [`Stream`] of blocks. A [`Topic`] creates such streams and sends
//! the same block to all of them.
use crate::{
    Address, AttachOptions, BlockLayout, Error, Lease, MemoryArea, MemoryBlock, Overflow, Publisher,
    Returned,
};
use flat::{Checker, Creator, Flat, View};
use std::cell::OnceCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use wit_bindgen::{FutureReader, StreamReader};

/// What can go wrong when passing data in shared memory
#[derive(Debug)]
pub enum CallError {
    /// The host couldn't attach, lease or read the block. `Error::Busy` for a [`Buffer`] or [`Owned`]
    /// means that a [`Block`] created from it is still in use.
    Attach(Error),
    /// the value couldn't be written
    Flat(flat::Error),
    /// the contents of the block are not a valid value of this type
    Invalid,
    /// The callee asks for a buffer of this size again and again, normally a larger one is
    /// provided automatically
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

/// Read access to the contents of a block, either by its owner or by a lease
trait Source {
    fn attach(&self) -> Result<MemoryArea, Error>;
    fn detach(&self);
    fn copy_to(&self, dest: MemoryArea) -> Result<(), Error>;
    fn is_checked(&self, schema: &[u8]) -> bool;
    fn minimum_size(&self) -> u32;
    fn layout(&self) -> BlockLayout;
}

impl Source for Lease {
    fn attach(&self) -> Result<MemoryArea, Error> {
        Lease::attach(self)
    }
    fn detach(&self) {
        Lease::detach(self)
    }
    fn copy_to(&self, dest: MemoryArea) -> Result<(), Error> {
        self.read(dest)
    }
    fn is_checked(&self, schema: &[u8]) -> bool {
        Lease::is_checked(self, schema)
    }
    fn minimum_size(&self) -> u32 {
        Lease::minimum_size(self)
    }
    fn layout(&self) -> BlockLayout {
        Lease::layout(self)
    }
}

impl Source for MemoryBlock {
    fn attach(&self) -> Result<MemoryArea, Error> {
        MemoryBlock::attach(self, AttachOptions::SHARED)
    }
    fn detach(&self) {
        // shared: nothing gets consumed
        MemoryBlock::detach(self, 0)
    }
    fn copy_to(&self, dest: MemoryArea) -> Result<(), Error> {
        self.read(dest)
    }
    fn is_checked(&self, schema: &[u8]) -> bool {
        MemoryBlock::is_checked(self, schema)
    }
    fn minimum_size(&self) -> u32 {
        MemoryBlock::minimum_size(self)
    }
    fn layout(&self) -> BlockLayout {
        MemoryBlock::layout(self)
    }
}

/// Attach and get the address as a pointer.
///
/// Storage is taken from what the component donated with [`MemoryBlock::add_storage`]. If this
/// isn't sufficient the linear memory grows, bypassing the allocator. The host reuses storage
/// after `detach`, so this ends once there is room for all simultaneous attachments.
fn attach(
    block: &(impl Source + ?Sized),
    attach: impl Fn() -> Result<MemoryArea, Error>,
) -> Result<(*mut u8, usize), Error> {
    let area = match attach() {
        Err(Error::NoStorage) => {
            grow_storage(block.minimum_size())?;
            attach()?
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
struct ReadGuard<'a, T: Copy> {
    block: &'a dyn Source,
    contents: Contents<'a>,
    phantom: PhantomData<T>,
}

impl<'a, T: Flat> ReadGuard<'a, T> {
    /// Get access and make sure that the contents are valid, so that looking at them can't fail afterwards
    fn new(block: &'a dyn Source) -> Result<Self, CallError> {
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

    fn copy(block: &dyn Source, size: u32) -> Result<Contents<'a>, Error> {
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        block.copy_to(MemoryArea {
            // Safety: an address is just a number
            addr: unsafe { Address::from_handle(buffer.as_mut_ptr() as usize as _) },
            size,
        })?;
        Ok(Contents::Copied(buffer, size as usize))
    }

    fn attach(block: &'a dyn Source) -> Result<Contents<'a>, Error> {
        let (addr, size) = attach(block, || block.attach())?;
        // Safety: the host mapped this area for us, all writers are excluded until we detach
        Ok(Contents::Attached(unsafe {
            std::slice::from_raw_parts(addr, size)
        }))
    }

    fn view(&self) -> View<'_, T> {
        View::new(self.contents.bytes())
    }
}

impl<T: Copy> Drop for ReadGuard<'_, T> {
    fn drop(&mut self) {
        if let Contents::Attached(_) = self.contents {
            self.block.detach();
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
    let options = AttachOptions::WRITE | AttachOptions::SHARED;
    let (addr, size) = attach(block, || block.attach(options))?;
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

/// Memory to write to, it belongs to us until we hand it over
#[derive(Debug)]
pub struct Buffer(MemoryBlock);

impl Buffer {
    pub fn new(size: u32) -> Self {
        Self(MemoryBlock::new(size))
    }

    /// Size in bytes
    pub fn capacity(&self) -> u32 {
        self.0.layout().size
    }

    /// Write a value in place and publish it, for example as an argument. This buffer can be used again
    /// as soon as the result (and all of its clones) is dropped, until then the error is `Error::Busy`.
    pub fn fill<T: Flat, F>(&mut self, f: F) -> Result<Block<T>, CallError>
    where
        F: for<'a> FnOnce(Creator<'a, T>) -> Result<View<'a, T>, flat::Error>,
    {
        write(&self.0, f)?;
        Ok(Block::from_lease(self.0.lease()?))
    }

    /// Write a value in place. The value takes over the buffer, an error returns it.
    pub fn write<T: Flat, F>(self, f: F) -> Result<Owned<T>, (Self, CallError)>
    where
        F: for<'a> FnOnce(Creator<'a, T>) -> Result<View<'a, T>, flat::Error>,
    {
        match write(&self.0, f) {
            Ok(()) => Ok(Owned::from_memory_block(self.0)),
            Err(e) => Err((self, e)),
        }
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
}

impl From<MemoryBlock> for Buffer {
    fn from(value: MemoryBlock) -> Self {
        Self(value)
    }
}

/// Buffers for the results of functions. A call hands over one of them and returns another one with the
/// result, which comes back to the pool when this [`Owned`] is dropped. So after some calls
/// there are enough buffers of a sufficient size, independent of the order.
#[derive(Clone, Debug)]
pub struct Pool(Arc<PoolState>);

#[derive(Debug)]
struct PoolState {
    /// Size of new buffers, smaller ones aren't kept. This grows if it isn't sufficient.
    size: AtomicU32,
    free: Mutex<Vec<Buffer>>,
}

impl Pool {
    /// `size` in bytes of a typical result, buffers are created on demand
    pub fn new(size: u32) -> Self {
        Self(Arc::new(PoolState {
            size: AtomicU32::new(size.max(1)),
            free: Default::default(),
        }))
    }

    /// Get an empty buffer: one which nobody reads any more, or a new one
    pub fn take(&self) -> Buffer {
        let size = self.0.size.load(Ordering::Relaxed);
        let mut free = self.0.free.lock().unwrap();
        free.retain(|buffer| buffer.capacity() >= size);
        // fails while there is a lease
        let position = free.iter().rposition(|buffer| buffer.0.clear().is_ok());
        match position {
            Some(position) => free.remove(position),
            None => Buffer::new(size),
        }
    }

    /// Keep a buffer for later
    pub fn put(&self, buffer: Buffer) {
        self.0.free.lock().unwrap().push(buffer);
    }

    /// Number of buffers in the pool, some of them can still be leased
    pub fn len(&self) -> usize {
        self.0.free.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// From now on results need this size
    fn grow(&self, size: u32) {
        self.0.size.fetch_max(size, Ordering::Relaxed);
    }

    /// Used by generated code: the result of a call which can't be repeated
    #[doc(hidden)]
    pub fn receive<T: Copy>(&self, block: MemoryBlock) -> Owned<T> {
        self.grow(block.layout().size);
        Owned {
            block: Some(block),
            pool: Some(self.clone()),
            phantom: PhantomData,
        }
    }

    /// Used by generated code: call a function until the buffer is large enough
    #[doc(hidden)]
    pub fn call(&self) -> Call<'_> {
        Call {
            pool: self,
            attempts: 0,
        }
    }
}

/// See [`Pool::call`]
#[doc(hidden)]
pub struct Call<'a> {
    pool: &'a Pool,
    attempts: u32,
}

impl Call<'_> {
    pub fn buffer(&mut self) -> MemoryBlock {
        self.attempts += 1;
        self.pool.take().0
    }

    /// `None`: the call didn't happen, repeat it with a larger buffer
    pub fn finish<T: Copy>(&mut self, returned: Returned) -> Option<Result<Owned<T>, CallError>> {
        // once is sufficient, unless the data changes meanwhile
        const LIMIT: u32 = 4;
        match returned {
            Ok(block) => Some(Ok(self.pool.receive(block))),
            Err(Overflow { unused, required }) => {
                self.pool.grow(required);
                self.pool.put(Buffer(unused));
                (self.attempts >= LIMIT).then_some(Err(CallError::Overflow(required)))
            }
        }
    }
}

/// A value of type `T` together with the memory it is in. Nobody else can change it, or
/// has access to it unless we [`lease`](Owned::lease) it.
pub struct Owned<T: Copy> {
    /// only `None` inside of `drop`
    block: Option<MemoryBlock>,
    pool: Option<Pool>,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Owned<T> {
    /// The contents are checked by [`Owned::read`]
    pub fn from_memory_block(block: MemoryBlock) -> Self {
        Self {
            block: Some(block),
            pool: None,
            phantom: PhantomData,
        }
    }

    /// Look at the contents in place, after checking them
    pub fn read<R>(&self, f: impl FnOnce(View<'_, T>) -> R) -> Result<R, CallError>
    where
        T: Flat,
    {
        let guard = ReadGuard::new(self.as_memory_block())?;
        Ok(f(guard.view()))
    }

    /// Share the contents, for example to pass them to another function. The memory can be used
    /// for something else after the last lease is dropped, a [`Pool`] takes care of this.
    pub fn lease(&self) -> Result<Block<T>, CallError> {
        Ok(Block::from_lease(self.as_memory_block().lease()?))
    }

    pub fn as_memory_block(&self) -> &MemoryBlock {
        self.block.as_ref().expect("not dropped")
    }

    /// Hand over the value, for example as the result of a function
    pub fn into_memory_block(mut self) -> MemoryBlock {
        self.block.take().expect("not dropped")
    }

    /// Use the memory for something else
    pub fn into_buffer(self) -> Buffer {
        Buffer(self.into_memory_block())
    }
}

impl<T: Copy> Drop for Owned<T> {
    fn drop(&mut self) {
        if let (Some(block), Some(pool)) = (self.block.take(), &self.pool) {
            pool.put(Buffer(block));
        }
    }
}

impl<T: Copy> std::fmt::Debug for Owned<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Owned").field(&self.block).finish()
    }
}

/// Shared read access to a block containing a `T`. Cloning it doesn't copy the contents.
pub struct Block<T: Copy> {
    lease: Lease,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Block<T> {
    /// The contents are checked by [`Block::read`]
    pub fn from_lease(lease: Lease) -> Self {
        Self {
            lease,
            phantom: PhantomData,
        }
    }

    /// Look at the contents in place, after checking them
    pub fn read<R>(&self, f: impl FnOnce(View<'_, T>) -> R) -> Result<R, CallError>
    where
        T: Flat,
    {
        let guard = ReadGuard::new(&self.lease)?;
        Ok(f(guard.view()))
    }

    pub fn as_lease(&self) -> &Lease {
        &self.lease
    }

    pub fn into_lease(self) -> Lease {
        self.lease
    }
}

impl<T: Copy> Clone for Block<T> {
    fn clone(&self) -> Self {
        Self::from_lease(self.lease.clone())
    }
}

impl<T: Copy> std::fmt::Debug for Block<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Block").field(&self.lease).finish()
    }
}

/// The result `borrow<T>` of a method: read access to a value which belongs to the resource. So it
/// can't outlive the resource, and the resource can't change the value meanwhile.
pub struct Borrowed<'a, T: Copy> {
    block: Block<T>,
    phantom: PhantomData<&'a ()>,
}

impl<T: Copy> Borrowed<'_, T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn new(lease: Lease) -> Self {
        Self {
            block: Block::from_lease(lease),
            phantom: PhantomData,
        }
    }

    /// Look at the contents in place, after checking them
    pub fn read<R>(&self, f: impl FnOnce(View<'_, T>) -> R) -> Result<R, CallError>
    where
        T: Flat,
    {
        self.block.read(f)
    }

    /// Pass the value to another function. Don't keep a clone of it: the resource needs its memory.
    pub fn as_block(&self) -> &Block<T> {
        &self.block
    }
}

impl<T: Copy> std::fmt::Debug for Borrowed<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Borrowed").field(&self.block).finish()
    }
}

/// An argument of an exported function. Nothing is attached or copied before [`Input::view`].
pub struct Input<'a, T: Copy> {
    lease: &'a Lease,
    guard: OnceCell<ReadGuard<'a, T>>,
}

impl<'a, T: Copy> Input<'a, T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn new(lease: &'a Lease) -> Self {
        Self {
            lease,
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
                let guard = ReadGuard::new(self.lease)?;
                self.guard.get_or_init(|| guard)
            }
        };
        Ok(guard.view())
    }

    /// Keep the argument after the call, or pass it on, without copying the contents.
    /// The caller can't reuse its buffer before this block is dropped.
    pub fn to_block(&self) -> Block<T> {
        Block::from_lease(self.lease.clone())
    }
}

/// An empty buffer for the result of an exported function, it belongs to the function now.
/// So use it for the result with [`Output::fill`], or keep it ([`Output::into_buffer`]) and return
/// any other [`Owned`] value.
pub struct Output<T: Copy> {
    buffer: Buffer,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Output<T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn new(block: MemoryBlock) -> Self {
        Self {
            buffer: Buffer(block),
            phantom: PhantomData,
        }
    }

    /// Size of the buffer
    pub fn capacity(&self) -> u32 {
        self.buffer.capacity()
    }

    /// Write the result in place. If the buffer of the caller is too small `f` is called again
    /// with larger ones, so it should only write the value and do nothing else. The caller keeps the larger
    /// one for its next calls.
    ///
    /// The result is the [`Reply`], or the [`Owned`] value for a function which can't be repeated.
    pub fn fill<F, R: From<Owned<T>>>(self, mut f: F) -> Result<R, CallError>
    where
        T: Flat,
        F: for<'b> FnMut(Creator<'b, T>) -> Result<View<'b, T>, flat::Error>,
    {
        const TOO_SMALL: CallError = CallError::Flat(flat::Error::BufferTooSmall);
        let mut buffer = self.buffer;
        let mut size = buffer.capacity().max(2048);
        loop {
            match buffer.write(&mut f) {
                Ok(value) => return Ok(value.into()),
                Err((_, CallError::Flat(flat::Error::BufferTooSmall))) => {}
                Err((_, e)) => return Err(e),
            }
            size = size.checked_mul(2).ok_or(TOO_SMALL)?;
            buffer = Buffer::new(size);
        }
    }

    /// Keep the buffer, for example to prepare the result of a later call
    pub fn into_buffer(self) -> Buffer {
        self.buffer
    }

    /// The buffer is too small, `required` is the size of a sufficient one. The caller repeats the call with
    /// a larger one, so this function must not have changed anything yet.
    pub fn overflow(self, required: u32) -> Reply<T> {
        Reply::Overflow(self.buffer, required)
    }
}

/// The result of an exported function. Create it with [`Output::fill`], or from any [`Owned`] value.
pub enum Reply<T: Copy> {
    Value(Owned<T>),
    /// An unused buffer and the required size, see [`Output::overflow`]
    Overflow(Buffer, u32),
}

impl<T: Copy> Reply<T> {
    /// Used by generated code
    #[doc(hidden)]
    pub fn into_returned(self) -> Returned {
        match self {
            Reply::Value(value) => Ok(value.into_memory_block()),
            Reply::Overflow(buffer, required) => Err(Overflow {
                unused: buffer.0,
                required,
            }),
        }
    }
}

impl<T: Copy> From<Owned<T>> for Reply<T> {
    fn from(value: Owned<T>) -> Self {
        Reply::Value(value)
    }
}

/// A `stream<T>` in shared memory: each element is a [`Block`], perhaps shared with other
/// subscribers of the same [`Topic`].
pub struct Stream<T: Copy> {
    reader: StreamReader<Lease>,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Stream<T> {
    /// Used by generated code, the contents are checked by [`Block::read`]
    pub fn new(reader: StreamReader<Lease>) -> Self {
        Self {
            reader,
            phantom: PhantomData,
        }
    }

    /// Wait for the next element, `None` after the end of the stream. The publisher can't reuse the
    /// memory before the block is dropped.
    pub async fn next(&mut self) -> Option<Block<T>> {
        self.reader.next().await.map(Block::from_lease)
    }

    pub fn into_inner(self) -> StreamReader<Lease> {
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
    reader: FutureReader<Lease>,
    phantom: PhantomData<fn() -> T>,
}

impl<T: Copy> Future<T> {
    /// Used by generated code, the contents are checked by [`Block::read`].
    ///
    /// To send a value create a future of a [`Lease`] with the generated `wit_future::new`,
    /// and write [`Block::into_lease`].
    pub fn new(reader: FutureReader<Lease>) -> Self {
        Self {
            reader,
            phantom: PhantomData,
        }
    }

    /// Wait for the value
    pub async fn get(self) -> Block<T> {
        Block::from_lease(self.reader.await)
    }

    pub fn into_inner(self) -> FutureReader<Lease> {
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
    pub async fn forward(&self, block: Block<T>) {
        self.publisher.forward(block.lease).await
    }
}
