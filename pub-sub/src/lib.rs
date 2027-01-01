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
    kind: Kind,
    // ranges (start, size) of the live partitions handed out from this block
    partitions: Mutex<Vec<(u32, u32)>>,
}

/// Shared read access, the type makes sure that nobody can write to it
#[cfg(feature = "symmetric")]
struct MyLease(Arc<MyMemory>);

/// Offering one message to a subscriber, the result is false if there is no reader any more
#[cfg(not(feature = "symmetric"))]
type Sending = Pin<Box<dyn Future<Output = bool>>>;
/// natively a task can move to another thread
#[cfg(feature = "symmetric")]
type Sending = Pin<Box<dyn Future<Output = bool> + Send>>;

/// The queue of one subscriber. A task sends the messages while there are any, it keeps
/// the queue alive after the publisher is gone.
struct Queue(Mutex<QueueState>);

struct QueueState {
    /// The oldest message with its number. Borrows `writer`, so it has to be dropped first
    /// (fields are dropped in this order).
    sending: Option<(u64, Sending)>,
    /// `None` if the subscriber is gone. Boxed, because `sending` contains its address.
    writer: Option<Box<StreamWriter<Lease>>>,
    waiting: VecDeque<(u64, Lease)>,
    limit: usize,
    /// is there a task?
    active: bool,
    /// the task waits for the subscriber to read
    waker: Option<Waker>,
}

impl Queue {
    fn new(writer: StreamWriter<Lease>, limit: u32) -> Arc<Self> {
        Arc::new(Queue(Mutex::new(QueueState {
            sending: None,
            writer: Some(Box::new(writer)),
            waiting: VecDeque::new(),
            limit: limit.max(1) as usize,
            active: false,
            waker: None,
        })))
    }

    /// false if the subscriber is gone
    fn push(self: &Arc<Self>, number: u64, message: Lease) -> bool {
        let mut state = self.0.lock().unwrap();
        if state.writer.is_none() {
            return false;
        }
        state.waiting.push_back((number, message));
        let is_full = state.waiting.len() + state.sending.is_some() as usize > state.limit;
        let start = !std::mem::replace(&mut state.active, true);
        drop(state);
        if is_full {
            self.remove_oldest();
        }
        if start {
            let queue = Clone::clone(self);
            wit_bindgen::spawn(std::future::poll_fn(move |cx| queue.poll_send(cx)));
        }
        true
    }

    /// number of the oldest message nobody has read
    fn oldest(&self) -> Option<u64> {
        let state = self.0.lock().unwrap();
        let sending = state.sending.as_ref().map(|s| s.0);
        sending.or(state.waiting.front().map(|w| w.0))
    }

    fn remove_oldest(&self) {
        let mut state = self.0.lock().unwrap();
        // This cancels it. If the subscriber has already read the message nothing gets lost.
        let sending = state.sending.take();
        let waiting = match sending {
            Some(_) => None,
            None => state.waiting.pop_front(),
        };
        let waker = state.waker.take();
        // dropping can call others
        drop(state);
        drop((sending, waiting));
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Send everything in the queue, one by one
    fn poll_send(&self, cx: &mut Context<'_>) -> Poll<()> {
        loop {
            let mut state = self.0.lock().unwrap();
            let next = state.sending.take().or_else(|| {
                let (number, message) = state.waiting.pop_front()?;
                let writer: *mut StreamWriter<Lease> = &mut **state.writer.as_mut()?;
                // Safety: the box isn't touched before `sending` is gone, see `QueueState`
                let writer = unsafe { &mut *writer };
                let send = async move { writer.write_one(message).await.is_none() };
                Some((number, Box::pin(send) as Sending))
            });
            let Some((number, mut sending)) = next else {
                state.active = false;
                return Poll::Ready(());
            };
            // the subscriber could react immediately
            drop(state);
            let result = sending.as_mut().poll(cx);
            let mut state = self.0.lock().unwrap();
            match result {
                Poll::Pending => {
                    state.sending = Some((number, sending));
                    state.waker = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                Poll::Ready(true) => {}
                Poll::Ready(false) => {
                    drop(sending);
                    let writer = state.writer.take();
                    let waiting = std::mem::take(&mut state.waiting);
                    state.active = false;
                    drop(state);
                    drop((writer, waiting));
                    return Poll::Ready(());
                }
            }
        }
    }
}

struct MyPublisher {
    element_size: u32,
    subscribers: Mutex<Vec<Arc<Queue>>>,
    /// number of messages published so far
    published: AtomicU64,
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
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll, Waker},
};

#[cfg(feature = "symmetric")]
use std::sync::atomic::{AtomicBool, AtomicU32};
#[cfg(feature = "symmetric")]
use wit_bindgen::rt::EventGenerator;

#[cfg(feature = "symmetric")]
use exchange::{
    Address, AttachOptions, BlockLayout, Bytes, GuestLease as _, GuestMemoryBlock as _, MemoryArea,
};
use exchange::{Error, Lease, MemoryBlock};
#[cfg(feature = "symmetric")]
use exports::test::shm::exchange;
use exports::test::shm::pub_sub;
#[cfg(feature = "canonical")]
use test::shm::exchange;
use wit_bindgen::StreamWriter;

#[cfg(feature = "symmetric")]
impl exchange::Guest for SharedImpl {
    type MemoryBlock = Arc<MyMemory>;
    type Lease = MyLease;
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
    fn with(address: *mut u8, capacity: u32, locks: Locks, kind: Kind) -> Arc<Self> {
        Arc::new(MyMemory {
            address,
            capacity,
            written: AtomicU32::new(0),
            locks,
            read_consumed: AtomicU32::new(0),
            shared: AtomicBool::new(false),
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
        MyMemory::with(address, size, Default::default(), Kind::Root)
    }

    /// False if the range is locked in a conflicting way, or if there is a partition: these are
    /// exclusive
    fn lock_range(&self, owner: *const MyMemory, start: u32, size: u32, write: bool) -> bool {
        // not released before the end, see `create-partition`
        let partitions = self.partitions.lock().unwrap();
        if !partitions.is_empty() {
            return false;
        }
        let start = self.address as usize + start as usize;
        let end = start + size as usize;
        let mut locks = self.locks.ranges.lock().unwrap();
        if locks
            .iter()
            .any(|l| l.start < end && start < l.end && (write || l.write))
        {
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

    fn lock(&self, owner: *const MyMemory, write: bool) -> bool {
        self.lock_range(owner, 0, self.capacity, write)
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

    fn is_used(&self, start: u32, size: u32) -> bool {
        let start = self.address as usize + start as usize;
        let end = start + size as usize;
        let locks = self.locks.ranges.lock().unwrap();
        locks.iter().any(|l| l.start < end && start < l.end)
    }

    /// Lease a part of the valid bytes
    fn new_lease(parent: &Arc<Self>, start: u32, size: u32) -> Result<Lease, Error> {
        if size == 0 {
            return Err(Error::Empty);
        }
        let lease = MyMemory::with(
            unsafe { parent.address.add(start as usize) },
            size,
            Clone::clone(&parent.locks),
            Kind::Lease(Clone::clone(parent)),
        );
        // all of it is valid and can be read any number of times
        lease.written.store(size, Ordering::Relaxed);
        lease.shared.store(true, Ordering::Relaxed);
        if !parent.lock_range(Arc::as_ptr(&lease), start, size, false) {
            return Err(Error::Busy);
        }
        Ok(Lease::new(MyLease(lease)))
    }

    // the common part of both types of handles

    fn attach_read(self: &Arc<Self>) -> Result<MemoryArea, Error> {
        if !self.lock(Arc::as_ptr(self), false) {
            return Err(Error::Busy);
        }
        let written = self.written.load(Ordering::Relaxed);
        if written == 0 {
            self.unlock(Arc::as_ptr(self));
            return Err(Error::Empty);
        }
        let shared = self.shared.load(Ordering::Relaxed);
        let consumed = if shared {
            self.read_consumed.load(Ordering::Relaxed)
        } else {
            0
        };
        Ok(MemoryArea {
            addr: unsafe { Address::from_handle(self.address as usize + consumed as usize) },
            size: written - consumed,
        })
    }

    fn is_checked(&self, schema: &[u8]) -> bool {
        let (start, size) = (self.address as usize, self.written.load(Ordering::Relaxed));
        (self.locks.checked.lock().unwrap().iter())
            .any(|c| c.0 == start && c.1 == size && c.2 == schema)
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

    fn read(self: &Arc<Self>, dest: MemoryArea) -> Result<(), Error> {
        // first of all, because dropping the address would free the memory of the caller
        let to = dest.addr.take_handle() as *mut u8;
        if !self.lock(Arc::as_ptr(self), false) {
            return Err(Error::Busy);
        }
        let valid = self.written.load(Ordering::Relaxed);
        let result = match valid {
            0 => Err(Error::Empty),
            _ if dest.size < valid => Err(Error::WrongSize),
            _ => {
                unsafe { std::ptr::copy_nonoverlapping(self.address, to, valid as usize) };
                Ok(())
            }
        };
        self.unlock(Arc::as_ptr(self));
        result
    }
}

#[cfg(feature = "symmetric")]
impl Drop for MyMemory {
    fn drop(&mut self) {
        match &self.kind {
            // Partitions and leases hold a reference to this block, so nobody uses it any more.
            Kind::Root => unsafe {
                std::alloc::dealloc(self.address, storage_layout(self.capacity))
            },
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
        if opt & AttachOptions::WRITE != AttachOptions::WRITE {
            return self.attach_read();
        }
        if !self.lock(Arc::as_ptr(self), true) {
            return Err(Error::Busy);
        }
        self.shared.store(
            opt & AttachOptions::SHARED == AttachOptions::SHARED,
            Ordering::Relaxed,
        );
        self.written.store(0, Ordering::Release);
        self.read_consumed.store(0, Ordering::Relaxed);
        Ok(MemoryArea {
            addr: unsafe { Address::from_handle(self.address as usize) },
            size: self.capacity,
        })
    }
    fn detach(&self, consumed: Bytes) {
        let write = self
            .unlock(Arc::as_ptr(self))
            .expect("detach without attach");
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
            self.locks
                .checked
                .lock()
                .unwrap()
                .push((start, size, schema));
        }
        self.detach(if valid { size } else { 0 });
        valid.then_some(()).ok_or(Error::Invalid)
    }
    fn is_checked(&self, schema: Vec<u8>) -> bool {
        MyMemory::is_checked(self, &schema)
    }
    fn clear(&self) -> Result<(), Error> {
        // also checks that nobody else uses it
        if !self.lock(Arc::as_ptr(self), true) {
            return Err(Error::Busy);
        }
        // All of the memory belongs to one process, so there is nobody to hide it from
        self.written.store(0, Ordering::Release);
        self.read_consumed.store(0, Ordering::Relaxed);
        self.unlock(Arc::as_ptr(self));
        Ok(())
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
    fn create_partition(&self, start: Bytes, size: Bytes) -> Result<MemoryBlock, Error> {
        let end = start as u64 + size as u64;
        if size == 0 || end > self.capacity as u64 {
            return Err(Error::OutOfRange);
        }
        // check and register under one lock
        let mut list = self.partitions.lock().unwrap();
        if list.iter().any(|&(s, n)| start < s + n && s < end as u32) {
            return Err(Error::Overlap);
        }
        // exclusive: neither attached nor leased
        if self.is_used(start, size) {
            return Err(Error::Busy);
        }
        list.push((start, size));
        drop(list);
        let address = unsafe { self.address.add(start as usize) };
        let partition = MyMemory::with(
            address,
            size,
            Clone::clone(&self.locks),
            Kind::Partition(Clone::clone(self), start),
        );
        // the part of the contents in this range
        let valid = self.written.load(Ordering::Relaxed).saturating_sub(start);
        partition.written.store(valid.min(size), Ordering::Relaxed);
        partition
            .shared
            .store(self.shared.load(Ordering::Relaxed), Ordering::Relaxed);
        Ok(MemoryBlock::new(partition))
    }
    async fn released(&self) {
        loop {
            let event = {
                // locked during the check, so that nothing gets missed
                let mut waiting = self.locks.waiting.lock().unwrap();
                if self.partitions.lock().unwrap().is_empty() && !self.is_used(0, self.capacity) {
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
    fn lease(&self) -> Result<Lease, Error> {
        // `written` is reset by attaching for write, so check this first
        if !self.lock(Arc::as_ptr(self), false) {
            return Err(Error::Busy);
        }
        let lease = MyMemory::new_lease(self, 0, self.written.load(Ordering::Relaxed));
        self.unlock(Arc::as_ptr(self));
        lease
    }
    fn layout(&self) -> BlockLayout {
        MyMemory::layout(self)
    }
    fn read(&self, dest: MemoryArea) -> Result<(), Error> {
        MyMemory::read(self, dest)
    }
}

#[cfg(feature = "symmetric")]
impl exchange::GuestLease for MyLease {
    fn clone(&self) -> Lease {
        // the same lease, natively it doesn't matter who detaches
        Lease::new(MyLease(Clone::clone(&self.0)))
    }
    fn attach(&self) -> Result<MemoryArea, Error> {
        self.0.attach_read()
    }
    fn detach(&self) {
        let attached = self.0.unlock(Arc::as_ptr(&self.0));
        attached.expect("detach without attach");
    }
    fn read(&self, dest: MemoryArea) -> Result<(), Error> {
        MyMemory::read(&self.0, dest)
    }
    fn create_partition(&self, start: Bytes, size: Bytes) -> Result<Lease, Error> {
        if size == 0 || start as u64 + size as u64 > self.0.capacity as u64 {
            return Err(Error::OutOfRange);
        }
        MyMemory::new_lease(&self.0, start, size)
    }
    fn is_checked(&self, schema: Vec<u8>) -> bool {
        MyMemory::is_checked(&self.0, &schema)
    }
    fn minimum_size(&self) -> Bytes {
        0
    }
    fn layout(&self) -> BlockLayout {
        MyMemory::layout(&self.0)
    }
}

impl MyPublisher {
    fn subscribe(&self, queue: u32) -> wit_bindgen::StreamReader<Lease> {
        let (writer, reader) = wit_stream::new::<Lease>();
        (self.subscribers.lock().unwrap()).push(Queue::new(writer, queue));
        reader
    }

    fn send(&self, lease: Lease) {
        let number = self.published.fetch_add(1, Ordering::Relaxed);
        let queues = self.subscribers.lock().unwrap().clone();
        let mut gone = Vec::new();
        for queue in queues {
            if !queue.push(number, lease_clone(&lease)) {
                gone.push(queue);
            }
        }
        (self.subscribers.lock().unwrap()).retain(|q| !gone.iter().any(|g| Arc::ptr_eq(g, q)));
    }

    /// Remove the oldest unread message from all queues, false if there is none
    fn remove_oldest(&self) -> bool {
        let queues = self.subscribers.lock().unwrap().clone();
        let Some(oldest) = queues.iter().filter_map(|q| q.oldest()).min() else {
            return false;
        };
        for queue in queues.iter().filter(|q| q.oldest() == Some(oldest)) {
            queue.remove_oldest();
        }
        true
    }
}

impl pub_sub::GuestSubscriber for Arc<MyPublisher> {
    fn get_stream(&self, queue: u32) -> wit_bindgen::StreamReader<Lease> {
        self.subscribe(queue)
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

fn lease_clone(lease: &Lease) -> Lease {
    #[cfg(feature = "symmetric")]
    let res = lease.get::<MyLease>().clone();
    #[cfg(feature = "canonical")]
    let res = Lease::clone(lease);
    res
}

impl pub_sub::GuestPublisher for Arc<MyPublisher> {
    fn new(elements: u32, element_size: u32) -> Self {
        assert!(elements > 0 && element_size > 0);
        Arc::new(MyPublisher {
            element_size,
            subscribers: Mutex::new(Vec::new()),
            published: AtomicU64::new(0),
            pool: (0..elements).map(|_| mem_new(element_size)).collect(),
            order: Mutex::new((0..elements as usize).collect()),
        })
    }
    async fn allocate(&self) -> MemoryBlock {
        loop {
            let order = self.order.lock().unwrap().clone();
            for index in order.iter().copied() {
                match mem(&self.pool[index]).create_partition(0, self.element_size) {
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
            // unread messages must not block the publisher
            if self.remove_oldest() {
                continue;
            }
            // Any of them is sufficient. The host can withdraw leases to fulfil this, so start with
            // the oldest one: `select_all` doesn't ask for more after the first success.
            let released = (order.iter()).map(|i| Box::pin(mem(&self.pool[*i]).released()));
            futures::future::select_all(released).await;
        }
    }
    async fn publish(&self, value: MemoryBlock) -> Result<(), Error> {
        // the publisher can't get this buffer again before the last lease is dropped
        self.send(mem(&value).lease()?);
        Ok(())
    }
    async fn forward(&self, value: Lease) {
        self.send(value);
    }
    fn subscribers(&self) -> pub_sub::Subscriber {
        pub_sub::Subscriber::new(Clone::clone(self))
    }

    fn get_stream(&self, queue: u32) -> wit_bindgen::StreamReader<Lease> {
        self.subscribe(queue)
    }
}
