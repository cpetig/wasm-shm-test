#[cfg(feature = "symmetric")]
wit_bindgen::generate!({
    path: "../wit/shm.wit",
    world: "impl",
});
#[cfg(feature = "canonical")]
wit_bindgen::generate!({
    path: "../wit/shm.wit",
    world: "impl2",
});

struct SharedImpl;

/// a locked byte range of an allocation: an attachment or a lease
#[cfg(feature = "symmetric")]
struct RangeLock {
    owner: *const MyMemory,
    start: usize,
    end: usize,
    write: bool,
}

/// Write is exclusive, read is shared: for each byte, independent of the handle used.
/// Shared by a block and everything derived from it.
#[cfg(feature = "symmetric")]
#[derive(Default)]
struct LockTable {
    ranges: Mutex<Vec<RangeLock>>,
    // calls of `released`, to check again after something changed
    waiting: Mutex<Vec<EventGenerator>>,
    // contents checked by `detach-checked`: start, size and type. Attaching a part of it
    // for writing removes it.
    checked: Mutex<Vec<(usize, u32, Vec<u8>)>>,
}

#[cfg(feature = "symmetric")]
type Locks = Arc<LockTable>;

#[cfg(feature = "symmetric")]
impl LockTable {
    fn notify(&self) {
        let waiting = std::mem::take(&mut *self.waiting.lock().unwrap());
        waiting.iter().for_each(|event| event.activate());
    }
}

#[cfg(feature = "symmetric")]
enum Kind {
    // frees the storage
    Root,
    // the storage belongs to someone else (`create-local`)
    Local,
    // keeps the parent's storage alive, and the range is registered
    // in the parent while this block lives (see Drop)
    Partition(Arc<MyMemory>, u32),
    // holds a read lock while it lives, keeps the parent alive
    Lease(#[allow(dead_code)] Arc<MyMemory>),
}

#[cfg(feature = "symmetric")]
struct MyMemory {
    address: *mut u8,
    capacity: u32,
    written: AtomicU32,
    read_consumed: AtomicU32,
    locks: Locks,
    shared: AtomicBool,
    // rights of every handle (and clone) of this block: false for read-only partitions
    // and leases
    writable: bool,
    kind: Kind,
    // ranges (start, size) of the live partitions handed out from this block
    partitions: Mutex<Vec<(u32, u32)>>,
}

struct MyPublisher {
    element_size: u32,
    subscribers: Mutex<Vec<StreamWriter<MemoryBlock>>>,
    // Publishers get a partition of one of these blocks, never the block itself. As partitions
    // can't overlap, `create-partition` fails as long as any handle to it exists, including
    // the leases sent to subscribers.
    pool: Vec<MemoryBlock>,
    // positions in the pool, the one allocated last is at the end
    order: Mutex<Vec<usize>>,
}

#[cfg(feature = "symmetric")]
struct Dummy;

export!(SharedImpl);

use std::{
    future::IntoFuture,
    sync::{
        Arc, Mutex,
    },
};

#[cfg(feature = "symmetric")]
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(feature = "symmetric")]
use wit_bindgen::rt::EventGenerator;

use exchange::{AttachOptions, Error, MemoryBlock};
#[cfg(feature = "symmetric")]
use exchange::{Address, BlockLayout, Bytes, GuestMemoryBlock as _, MemoryArea};
#[cfg(feature = "symmetric")]
use exports::test::shm::exchange;
use exports::test::shm::pub_sub;
#[cfg(feature = "canonical")]
use test::shm::exchange;
use wit_bindgen::StreamWriter;

#[cfg(feature = "symmetric")]
impl exchange::Guest for SharedImpl {
    type MemoryBlock = Arc<MyMemory>;
    type Address = Dummy;
}

impl pub_sub::Guest for SharedImpl {
    type Publisher = Arc<MyPublisher>;
    type Subscriber = Arc<MyPublisher>;
}

#[cfg(feature = "symmetric")]
impl exchange::GuestAddress for Dummy {}

#[cfg(feature = "symmetric")]
fn storage_layout(size: u32) -> std::alloc::Layout {
    // allocating zero bytes is undefined
    std::alloc::Layout::from_size_align(size.max(1) as usize, 8).unwrap()
}

#[cfg(feature = "symmetric")]
impl MyMemory {
    fn with(
        address: *mut u8,
        capacity: u32,
        writable: bool,
        locks: Locks,
        kind: Kind,
    ) -> Arc<Self> {
        Arc::new(MyMemory {
            address,
            capacity,
            written: AtomicU32::new(0),
            locks,
            read_consumed: AtomicU32::new(0),
            shared: AtomicBool::new(false),
            writable,
            kind,
            partitions: Mutex::new(Vec::new()),
        })
    }

    fn new(size: u32) -> Arc<Self> {
        let layout = storage_layout(size);
        let address = unsafe { std::alloc::alloc(layout) };
        if address.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        MyMemory::with(address, size, true, Default::default(), Kind::Root)
    }

    /// false if a part of the range is locked in a conflicting way
    fn lock(&self, owner: *const MyMemory, size: u32, write: bool) -> bool {
        let start = self.address as usize;
        let end = start + size as usize;
        let mut locks = self.locks.ranges.lock().unwrap();
        if locks.iter().any(|l| l.start < end && start < l.end && (write || l.write)) {
            return false;
        }
        if write {
            let mut checked = self.locks.checked.lock().unwrap();
            checked.retain(|c| c.0 >= end || start >= c.0 + c.1 as usize);
        }
        locks.push(RangeLock {
            owner,
            start,
            end,
            write,
        });
        true
    }

    /// release the last lock of this owner, returns whether it was for writing
    fn unlock(&self, owner: *const MyMemory) -> Option<bool> {
        let mut locks = self.locks.ranges.lock().unwrap();
        let pos = locks.iter().rposition(|l| std::ptr::eq(l.owner, owner))?;
        let write = locks.remove(pos).write;
        drop(locks);
        self.locks.notify();
        Some(write)
    }
}

#[cfg(feature = "symmetric")]
impl Drop for MyMemory {
    fn drop(&mut self) {
        match &self.kind {
            // Partitions and leases hold a reference to this block, so nobody uses it any more.
            Kind::Root => unsafe { std::alloc::dealloc(self.address, storage_layout(self.capacity)) },
            Kind::Local => {}
            // last handle of a partition is gone: its range is free again
            Kind::Partition(parent, start) => {
                let mut list = parent.partitions.lock().unwrap();
                if let Some(pos) = list.iter().position(|&r| r == (*start, self.capacity)) {
                    list.swap_remove(pos);
                }
                drop(list);
                self.locks.notify();
            }
            Kind::Lease(_) => {}
        }
        // attachments, and the lock of a lease: the owner can write again
        while self.unlock(self).is_some() {}
    }
}

fn mem_new(size: u32) -> MemoryBlock {
    #[cfg(feature = "symmetric")]
    let res: MemoryBlock = MemoryBlock::new(MyMemory::new(size));
    #[cfg(feature = "canonical")]
    let res = MemoryType::new(size);
    res
}

#[cfg(feature = "symmetric")]
impl exchange::GuestMemoryBlock for Arc<MyMemory> {
    fn new(size: Bytes) -> Self {
        MyMemory::new(size)
    }
    fn attach(&self, opt: AttachOptions) -> Result<MemoryArea, Error> {
        if opt & AttachOptions::WRITE == AttachOptions::WRITE {
            if !self.writable {
                return Err(Error::ReadOnly);
            }
            if !self.lock(Arc::as_ptr(self), self.capacity, true) {
                return Err(Error::Busy);
            }
            self.shared.store(
                opt & AttachOptions::SHARED == AttachOptions::SHARED,
                Ordering::Relaxed,
            );
            self.written.store(0, Ordering::Release);
            Ok(MemoryArea {
                addr: unsafe { Address::from_handle(self.address as usize) },
                size: self.capacity,
            })
        } else {
            if !self.lock(Arc::as_ptr(self), self.capacity, false) {
                return Err(Error::Busy);
            }
            let shared = self.shared.load(Ordering::Relaxed);
            let consumed = if shared {
                self.read_consumed.load(Ordering::Relaxed)
            } else {
                0
            };
            Ok(MemoryArea {
                addr: unsafe { Address::from_handle(self.address as usize + consumed as usize) },
                size: self.written.load(Ordering::Relaxed) - consumed,
            })
        }
    }
    fn detach(&self, consumed: Bytes) {
        let write = self.unlock(Arc::as_ptr(self)).expect("detach without attach");
        if write {
            self.written.store(consumed, Ordering::Release);
        } else {
            let shared = self.shared.load(Ordering::Relaxed);
            if !shared {
                // several readers may be attached (read is shared), each consumes its part
                self.read_consumed.fetch_add(consumed, Ordering::Release);
            }
        }
    }
    fn detach_checked(&self, consumed: Bytes, schema: Vec<u8>) -> Result<(), Error> {
        let schema_error = "invalid description of a type";
        let parsed = flat::schema::Schema::parse(&schema).expect(schema_error);
        let owner = Arc::as_ptr(self);
        let is_writer = (self.locks.ranges.lock().unwrap().iter())
            .rfind(|l| std::ptr::eq(l.owner, owner))
            .expect("detach without attach")
            .write;
        if !is_writer {
            self.detach(consumed);
            return Err(Error::ReadOnly);
        }
        let size = consumed.min(self.capacity);
        // Safety: this block is still locked for us
        let contents = unsafe { std::slice::from_raw_parts(self.address, size as usize) };
        let valid = parsed.check(contents);
        if valid {
            let start = self.address as usize;
            self.locks.checked.lock().unwrap().push((start, size, schema));
        }
        self.detach(if valid { size } else { 0 });
        valid.then_some(()).ok_or(Error::Invalid)
    }
    fn is_checked(&self, schema: Vec<u8>) -> bool {
        let (start, size) = (self.address as usize, self.written.load(Ordering::Relaxed));
        (self.locks.checked.lock().unwrap().iter())
            .any(|c| c.0 == start && c.1 == size && c.2 == schema)
    }
    fn minimum_size(&self) -> Bytes {
        0
    }
    fn optimum_size(_count: u32, _size: Bytes) -> Bytes {
        0
    }
    fn add_storage(_buffer: MemoryArea) -> Result<(), Error> {
        todo!()
    }
    fn create_local(buffer: MemoryArea) -> MemoryBlock {
        MemoryBlock::new(MyMemory::with(
            buffer.addr.take_handle() as *mut u8,
            buffer.size,
            true,
            Default::default(),
            Kind::Local,
        ))
    }
    fn clone(&self) -> MemoryBlock {
        // shares the Arc, so rights and attach state are shared with the clone
        MemoryBlock::new(Clone::clone(self))
    }
    fn create_partition(
        &self,
        start: Bytes,
        size: Bytes,
        mode: AttachOptions,
    ) -> Result<MemoryBlock, Error> {
        let write = mode & AttachOptions::WRITE == AttachOptions::WRITE;
        if write && !self.writable {
            return Err(Error::ReadOnly);
        }
        let end = start as u64 + size as u64;
        if size == 0 || end > self.capacity as u64 {
            return Err(Error::OutOfRange);
        }
        // check and register under one lock
        let mut list = self.partitions.lock().unwrap();
        if list.iter().any(|&(s, n)| start < s + n && s < end as u32) {
            return Err(Error::Overlap);
        }
        list.push((start, size));
        drop(list);
        let address = unsafe { self.address.add(start as usize) };
        let partition = MyMemory::with(
            address,
            size,
            write,
            Clone::clone(&self.locks),
            Kind::Partition(Clone::clone(self), start),
        );
        // the part of the contents in this range
        let valid = self.written.load(Ordering::Relaxed).saturating_sub(start);
        partition.written.store(valid.min(size), Ordering::Relaxed);
        partition.shared.store(self.shared.load(Ordering::Relaxed), Ordering::Relaxed);
        Ok(MemoryBlock::new(partition))
    }
    async fn released(&self) {
        loop {
            let event = {
                // locked during the check, so that nothing gets missed
                let mut waiting = self.locks.waiting.lock().unwrap();
                let start = self.address as usize;
                let end = start + self.capacity as usize;
                let locks = self.locks.ranges.lock().unwrap();
                if self.partitions.lock().unwrap().is_empty()
                    && !locks.iter().any(|l| l.start < end && start < l.end)
                {
                    return;
                }
                let event = EventGenerator::new();
                let subscription = event.subscribe();
                waiting.push(event);
                subscription
            };
            wit_bindgen::rt::async_support::wait_on(event).await;
        }
    }
    fn lease(&self) -> Result<MemoryBlock, Error> {
        // `written` is reset by attaching for write, so check this first
        if !self.lock(Arc::as_ptr(self), 1, false) {
            return Err(Error::Busy);
        }
        let size = self.written.load(Ordering::Relaxed);
        self.unlock(Arc::as_ptr(self));
        if size == 0 {
            return Err(Error::Empty);
        }
        let lease = MyMemory::with(
            self.address,
            size,
            false,
            Clone::clone(&self.locks),
            Kind::Lease(Clone::clone(self)),
        );
        // all of it is valid and can be read any number of times
        lease.written.store(size, Ordering::Relaxed);
        lease.shared.store(true, Ordering::Relaxed);
        if !self.lock(Arc::as_ptr(&lease), size, false) {
            return Err(Error::Busy);
        }
        Ok(MemoryBlock::new(lease))
    }
    fn layout(&self) -> BlockLayout {
        BlockLayout {
            size: self.capacity,
            valid: self.written.load(Ordering::Relaxed),
            // nothing gets mapped
            prefer_attach: true,
            alignment: 1 << (self.address as usize).trailing_zeros().min(3),
        }
    }
    fn read(&self, dest: MemoryArea) -> Result<(), Error> {
        // first of all, because dropping the address would free the memory of the caller
        let to = dest.addr.take_handle() as *mut u8;
        if !self.lock(Arc::as_ptr(self), self.capacity, false) {
            return Err(Error::Busy);
        }
        let valid = self.written.load(Ordering::Relaxed);
        if dest.size < valid {
            self.unlock(Arc::as_ptr(self));
            return Err(Error::WrongSize);
        }
        unsafe { std::ptr::copy_nonoverlapping(self.address, to, valid as usize) };
        self.unlock(Arc::as_ptr(self));
        Ok(())
    }
}

impl pub_sub::GuestSubscriber for Arc<MyPublisher> {
    fn get_stream(&self) -> wit_bindgen::StreamReader<MemoryBlock> {
        let s = wit_stream::new::<MemoryBlock>();
        self.subscribers.lock().unwrap().push(s.0);
        s.1
    }

    fn clone(original: pub_sub::SubscriberBorrow<'_>) -> pub_sub::Subscriber {
        pub_sub::Subscriber::new(Clone::clone(original.get::<Arc<MyPublisher>>()))
    }
}

#[cfg(feature = "symmetric")]
type MemoryType = Arc<MyMemory>;

#[cfg(feature = "canonical")]
type MemoryType = exchange::MemoryBlock;

/// access to the methods of a block
#[cfg(feature = "symmetric")]
fn mem(block: &MemoryBlock) -> &MemoryType {
    block.get::<MemoryType>()
}

#[cfg(feature = "canonical")]
fn mem(block: &MemoryBlock) -> &MemoryType {
    block
}

fn mem_clone(obj: &MemoryBlock) -> MemoryBlock {
    #[cfg(feature = "symmetric")]
    let res = MemoryBlock::new(Clone::clone(mem(obj)));
    #[cfg(feature = "canonical")]
    let res = MemoryType::clone(obj);
    res
}

impl pub_sub::GuestPublisher for Arc<MyPublisher> {
    fn new(elements: u32, element_size: u32) -> Self {
        assert!(elements > 0 && element_size > 0);
        Arc::new(MyPublisher {
            element_size,
            subscribers: Mutex::new(Vec::new()),
            pool: (0..elements).map(|_| mem_new(element_size)).collect(),
            order: Mutex::new((0..elements as usize).collect()),
        })
    }
    async fn allocate(&self) -> MemoryBlock {
        loop {
            let order = self.order.lock().unwrap().clone();
            for index in order.iter().copied() {
                match mem(&self.pool[index]).create_partition(
                    0,
                    self.element_size,
                    AttachOptions::WRITE,
                ) {
                    Ok(block) => {
                        let mut order = self.order.lock().unwrap();
                        order.retain(|i| *i != index);
                        order.push(index);
                        return block;
                    }
                    Err(Error::Overlap) => {}
                    Err(e) => panic!("allocate: {}", e.message()),
                }
            }
            // Any of them is sufficient. The host can withdraw leases to fulfil this, so start with
            // the oldest one: `select_all` doesn't ask for more after the first success.
            let released = (order.iter()).map(|i| Box::pin(mem(&self.pool[*i]).released()));
            futures::future::select_all(released).await;
        }
    }
    fn publish(&self, value: MemoryBlock) -> Result<(), Error> {
        use futures::Future;
        let lease = mem(&value).lease()?;
        for i in self.subscribers.lock().unwrap().iter_mut() {
            let new_buffer = mem_clone(&lease);
            let fut = i.write(vec![new_buffer]).into_future();
            let waker = futures::task::Waker::noop();
            let mut ctx = futures::task::Context::from_waker(&waker);
            let mut pinned = std::pin::pin!(fut);
            match pinned.as_mut().poll(&mut ctx) {
                std::task::Poll::Ready(_) => {}
                std::task::Poll::Pending => (),
            }
            // a pending write is dropped here: slow subscribers miss values (see README)
        }
        Ok(())
    }
    fn subscribers(&self) -> pub_sub::Subscriber {
        pub_sub::Subscriber::new(Clone::clone(self))
    }

    fn get_stream(&self) -> wit_bindgen::StreamReader<MemoryBlock> {
        let s = wit_stream::new::<MemoryBlock>();
        self.subscribers.lock().unwrap().push(s.0);
        s.1
    }
}
