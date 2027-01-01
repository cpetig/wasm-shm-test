use std::collections::HashMap;

use wasmtime::{
    component::{Component, Linker},
    Config, Engine, Store,
};
use wasmtime_wasi::{
    self, p2::bindings::Command, ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView,
};
use wasmtime_wasi_io::IoView;

wasmtime::component::bindgen!({
    path: "../wit/shm.wit",
    world: "main",
    with: {
        "test:shm/exchange.memory-block": MyMemory,
        "test:shm/exchange.lease": MyLease,
        "test:shm/exchange.address": MyAddress,
    }
});

fn page_size() -> u64 {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as u64 }
}

/// do both ranges touch a common page?
fn same_pages(start1: u64, end1: u64, start2: u64, end2: u64) -> bool {
    let page = page_size();
    start1 / page * page < end2.next_multiple_of(page)
        && start2 / page * page < end1.next_multiple_of(page)
}

/// a locked byte range of a storage: an attachment or a lease
struct RangeLock {
    id: u64,
    start: u64,
    end: u64,
    write: bool,
    lease: bool,
}

#[derive(Default)]
struct Locks {
    next_id: u64,
    ranges: Vec<RangeLock>,
}

/// the unlinked temp file backing a block and all of its partitions
pub struct Storage {
    file: i32,
    /// size in bytes, the file has the same
    size: u32,
    /// write is exclusive, read is shared: for each byte, independent of the handle used
    locks: std::sync::Mutex<Locks>,
    /// something was unlocked, or a partition is gone
    released: tokio::sync::Notify,
    /// all partitions and leases, to find the leases to withdraw
    blocks: std::sync::Mutex<Vec<std::sync::Weak<MyMemoryInner>>>,
    /// Ranges with checked contents (start, size, type), these don't overlap: before the next
    /// check somebody has to attach the range for writing, which removes the previous result.
    checked: std::sync::Mutex<Vec<(u64, u32, Vec<u8>)>>,
    /// Ranges (start, end) which perhaps aren't zero, and who has written them. Handles move between
    /// components without notice, so this is how the host recognizes a new owner.
    written: std::sync::Mutex<Vec<(u64, u64, MemoryId)>>,
    /// The whole file, mapped by the host when needed (up to the end of the last page): address and size
    view: std::sync::OnceLock<(usize, usize)>,
}

impl Storage {
    fn new(size: u32) -> Self {
        use std::ffi::c_char;

        let mut chars = c"shm_XXXXXX".to_bytes_with_nul().iter().map(|c| *c as i8);
        let mut name: [i8; 11] = std::array::from_fn(|_n| chars.next().unwrap());
        let file = unsafe { libc::mkstemp(&mut name as *mut i8) };
        unsafe { libc::unlink(&name as *const c_char) };
        unsafe { libc::lseek64(file, (size as i64) - 1, libc::SEEK_SET) };
        unsafe { libc::write(file, (&0u8 as *const u8).cast(), 1) };
        Storage {
            file,
            size,
            locks: Default::default(),
            released: Default::default(),
            blocks: Default::default(),
            checked: Default::default(),
            written: Default::default(),
            view: Default::default(),
        }
    }

    /// Access for the host. The caller makes sure that no guest uses these bytes: it has just
    /// detached them after writing, and no guest runs meanwhile.
    #[allow(clippy::mut_from_ref)]
    unsafe fn contents(&self, start: u64, size: usize) -> &mut [u8] {
        let (address, len) = *self.view.get_or_init(|| {
            let len = (self.size as u64).next_multiple_of(page_size()) as usize;
            let prot = libc::PROT_READ | libc::PROT_WRITE;
            let address = unsafe {
                let null = std::ptr::null_mut();
                libc::mmap64(null, len, prot, libc::MAP_SHARED, self.file, 0)
            };
            assert_ne!(address, libc::MAP_FAILED);
            (address as usize, len)
        });
        assert!(start + size as u64 <= len as u64);
        // Safety: inside of the mapping, which lives as long as `self`
        unsafe { std::slice::from_raw_parts_mut((address as *mut u8).add(start as usize), size) }
    }

    /// Parts of this range which a different component has written
    fn written_by_others(&self, start: u64, end: u64, me: MemoryId) -> Vec<(u64, u64)> {
        (self.written.lock().unwrap().iter())
            .filter(|w| w.2 != me && w.0 < end && start < w.1)
            .map(|w| (w.0.max(start), w.1.min(end)))
            .collect()
    }

    fn set_writer(&self, start: u64, end: u64, writer: MemoryId) {
        let mut written = self.written.lock().unwrap();
        let mut result = vec![(start, end, writer)];
        for (s, e, w) in written.drain(..) {
            // what is left of it on both sides
            result.extend(
                [(s, e.min(start), w), (s.max(end), e, w)]
                    .into_iter()
                    .filter(|r| r.0 < r.1),
            );
        }
        *written = result;
    }

    /// The pages of a block become visible to others when it is published, so remove what is
    /// left of previous contents behind the `valid` bytes.
    /// The writer of this block had exclusive access to all of its `size` bytes.
    fn clear_rest(&self, start: u64, valid: u32, size: u32) {
        let page = page_size();
        let from = start + valid as u64;
        let last_page = from.next_multiple_of(page);
        let end = start + size as u64;
        // nobody owns the rest of the last page of the file
        let is_last = end == self.size as u64;
        let to = if is_last {
            last_page
        } else {
            last_page.min(end)
        };
        // nothing to publish: `lease` fails
        if valid > 0 && from < to {
            unsafe { self.contents(from, (to - from) as usize) }.fill(0);
        }
    }

    /// Are these bytes a valid value? The result is remembered, and everything which doesn't
    /// belong to the value is cleared. The caller makes sure that nobody uses these bytes.
    fn check(&self, start: u64, size: u32, schema: Vec<u8>) -> wasmtime::Result<bool> {
        let parsed = flat::schema::Schema::parse(&schema)
            .ok_or_else(|| wasmtime::Error::msg("invalid description of a type"))?;
        let valid = parsed.check_and_clear(unsafe { self.contents(start, size as usize) });
        if valid {
            self.checked.lock().unwrap().push((start, size, schema));
        }
        Ok(valid)
    }

    fn is_checked(&self, start: u64, size: u32, schema: &[u8]) -> bool {
        (self.checked.lock().unwrap().iter()).any(|c| c.0 == start && c.1 == size && c.2 == schema)
    }

    /// `None` if a part of the range is locked in a conflicting way
    fn lock(&self, start: u64, size: u32, write: bool, lease: bool) -> Option<u64> {
        let end = start + size as u64;
        let mut locks = self.locks.lock().unwrap();
        if (locks.ranges.iter()).any(|l| l.start < end && start < l.end && (write || l.write)) {
            return None;
        }
        if write {
            (self.checked.lock().unwrap()).retain(|c| c.0 >= end || start >= c.0 + c.1 as u64);
        }
        let id = locks.next_id;
        locks.next_id += 1;
        locks.ranges.push(RangeLock {
            id,
            start,
            end,
            write,
            lease,
        });
        Some(id)
    }

    fn unlock(&self, id: u64) {
        self.locks.lock().unwrap().ranges.retain(|l| l.id != id);
        self.released.notify_waiters();
    }

    /// Is a lease in one of these pages?
    fn has_lease(&self, file_off: u64, len: u32) -> bool {
        let locks = self.locks.lock().unwrap();
        (locks.ranges.iter())
            .any(|l| l.lease && same_pages(l.start, l.end, file_off, file_off + len as u64))
    }

    fn is_locked(&self, start: u64, size: u32) -> bool {
        let end = start + size as u64;
        let locks = self.locks.lock().unwrap();
        locks.ranges.iter().any(|l| l.start < end && start < l.end)
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        unsafe { libc::close(self.file) };
        if let Some((address, len)) = self.view.get() {
            unsafe { libc::munmap(*address as *mut _, *len) };
        }
    }
}

enum Kind {
    Root,
    /// keeps the parent (and thus the registry) alive, remembers our range
    Partition {
        parent: std::sync::Arc<MyMemoryInner>,
        start: u32,
    },
    /// holds a read lock, keeps the parent (perhaps a lease, too) alive.
    /// `None` after the host has withdrawn it
    Lease(std::sync::Mutex<Option<(std::sync::Arc<MyMemoryInner>, u64)>>),
}

/// a block, partition or lease, only the latter has clones which share this
pub struct MyMemoryInner {
    storage: std::sync::Arc<Storage>,
    /// position of this block inside of the file
    offset: u64,
    size: u32,
    /// number of bytes with contents, see `detach`
    valid: std::sync::atomic::AtomicU32,
    kind: Kind,
    /// ranges (start, size) of the live partitions of this block
    partitions: std::sync::Mutex<Vec<(u32, u32)>>,
    /// number of handles the guests have, zero if only something derived from it is left
    handles: std::sync::atomic::AtomicU32,
}

impl MyMemoryInner {
    fn new(size: u32) -> Self {
        MyMemoryInner {
            storage: std::sync::Arc::new(Storage::new(size)),
            offset: 0,
            size,
            valid: 0.into(),
            kind: Kind::Root,
            partitions: Default::default(),
            handles: Default::default(),
        }
    }

    /// bytes between the page boundary at or below our start and our start
    fn interior(&self) -> u64 {
        self.offset % page_size()
    }

    /// A partition is exclusive: the whole block can't be used meanwhile
    fn is_divided(&self) -> bool {
        !self.partitions.lock().unwrap().is_empty()
    }

    fn parent(&self) -> Option<std::sync::Arc<MyMemoryInner>> {
        match &self.kind {
            Kind::Root => None,
            Kind::Partition { parent, .. } => Some(std::sync::Arc::clone(parent)),
            Kind::Lease(state) => (state.lock().unwrap().as_ref()).map(|s| s.0.clone()),
        }
    }

    /// The host took back this lease, or the one it is a part of
    fn withdrawn(&self) -> bool {
        matches!(&self.kind, Kind::Lease(state) if state.lock().unwrap().is_none())
            || self.parent().is_some_and(|p| p.withdrawn())
    }

    /// Is this derived from `other`, and if so: is there a lease in between (or is it one)?
    fn derived_from(&self, other: &MyMemoryInner) -> Option<bool> {
        let parent = self.parent()?;
        let lease = matches!(self.kind, Kind::Lease(_));
        if std::ptr::eq(&*parent, other) {
            return Some(lease);
        }
        parent.derived_from(other).map(|l| l || lease)
    }

    /// The owner needs this block again: withdraw all of its leases, but only if nothing else is
    /// in the way. Neither an attachment, nor a partition somebody can still write to or publish.
    fn withdraw_leases(&self) {
        let blocks: Vec<_> = (self.storage.blocks.lock().unwrap().iter())
            .filter_map(|b| b.upgrade())
            .collect();
        let mut leases = Vec::new();
        for block in &blocks {
            match block.derived_from(self) {
                Some(false) if block.handles.load(std::sync::atomic::Ordering::Relaxed) > 0 => {
                    return
                }
                Some(true) => {
                    if let Kind::Lease(state) = &block.kind {
                        leases.push(state);
                    }
                }
                _ => {}
            }
        }
        let ids: Vec<u64> = (leases.iter())
            .filter_map(|l| l.lock().unwrap().as_ref().map(|s| s.1))
            .collect();
        let end = self.offset + self.size as u64;
        if (self.storage.locks.lock().unwrap().ranges.iter())
            .any(|l| l.start < end && self.offset < l.end && !ids.contains(&l.id))
        {
            return;
        }
        for lease in leases {
            let state = lease.lock().unwrap().take();
            if let Some((_parent, lock)) = state {
                self.storage.unlock(lock);
            }
        }
    }
}

impl Drop for MyMemoryInner {
    fn drop(&mut self) {
        match &self.kind {
            Kind::Root => {}
            // last handle of a partition is gone: its range is free again
            Kind::Partition { parent, start } => {
                let mut list = parent.partitions.lock().unwrap();
                if let Some(pos) = list.iter().position(|&r| r == (*start, self.size)) {
                    list.swap_remove(pos);
                }
                drop(list);
                self.storage.released.notify_waiters();
            }
            // the owner can write again
            Kind::Lease(state) => {
                if let Some((_parent, lock)) = state.lock().unwrap().take() {
                    self.storage.unlock(lock);
                }
            }
        }
    }
}

/// one attachment of a handle
struct Attached {
    /// the donated storage it was taken from
    linear: MemoryId,
    region: usize,
    /// offset of the mapping inside of that region
    region_off: u32,
    /// the range of the storage locked by this attachment
    lock: u64,
    write: bool,
}

#[derive(Clone)]
pub struct MyMemory {
    inner: std::sync::Arc<MyMemoryInner>,
    // the attachments of this handle (not shared with clones), detach pops the last one
    attached: std::sync::Arc<std::sync::Mutex<Vec<Attached>>>,
}

impl MyMemory {
    /// a handle for a guest, `dtor` is the counterpart
    fn new(inner: std::sync::Arc<MyMemoryInner>) -> Self {
        inner
            .handles
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        MyMemory {
            inner,
            attached: Default::default(),
        }
    }

    /// the first handle of a new partition or lease
    fn derived(inner: MyMemoryInner) -> Self {
        let inner = std::sync::Arc::new(inner);
        let mut blocks = inner.storage.blocks.lock().unwrap();
        blocks.retain(|b| b.strong_count() > 0);
        blocks.push(std::sync::Arc::downgrade(&inner));
        drop(blocks);
        Self::new(inner)
    }
}

unsafe impl Send for MyMemory {}
unsafe impl Sync for MyMemory {}

/// A handle for shared read access, the type makes sure that nobody can write to it
pub struct MyLease(MyMemory);

/// Both types of handles
trait Handle: Send + 'static {
    fn memory(&self) -> &MyMemory;
}

impl Handle for MyMemory {
    fn memory(&self) -> &MyMemory {
        self
    }
}

impl Handle for MyLease {
    fn memory(&self) -> &MyMemory {
        &self.0
    }
}

pub struct MyAddress;

/// a mapped piece of the donated storage
struct Piece {
    /// position inside of the region and size, both page aligned (on the host)
    off: u32,
    len: u32,
    /// what is mapped there
    storage: std::sync::Weak<Storage>,
    file_off: u64,
    write: bool,
    /// false: kept for the next `attach`
    attached: bool,
    /// attached for writing, a read attachment can use a writable mapping as well
    writing: bool,
    last_use: u64,
}

/// storage donated by add-storage, handed out in page aligned pieces
struct Mapping {
    addr: u32,
    size: u32,
    /// pieces in use
    used: Vec<Piece>,
}

impl Mapping {
    /// find room for `len` bytes (a multiple of the page size) at a page boundary of the
    /// guest's address space, `linear` is the host address of the linear memory
    fn find_room(&self, linear: *mut u8, len: u32) -> Option<u32> {
        let pagesize = page_size();
        let base = linear as u64 + self.addr as u64;
        let first = (base.next_multiple_of(pagesize) - base) as u32;
        let mut candidate = first;
        let mut used: Vec<_> = self.used.iter().map(|p| (p.off, p.len)).collect();
        used.sort();
        for (s, n) in used {
            if candidate as u64 + len as u64 <= s as u64 {
                break;
            }
            candidate = candidate.max(s + n);
        }
        (candidate as u64 + len as u64 <= self.size as u64).then_some(candidate)
    }

    /// Remove the mapping of a piece: put zero filled anonymous memory there instead of leaving
    /// a hole (munmap) in the guest's linear memory
    fn unmap(&mut self, linear: *mut u8, index: usize) {
        let piece = self.used.swap_remove(index);
        let res = unsafe {
            libc::mmap(
                linear
                    .byte_add(self.addr as usize + piece.off as usize)
                    .cast(),
                piece.len as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert!(res != libc::MAP_FAILED);
    }
}

impl Buffers {
    /// Map a part of the file (page aligned) into one of the donated regions, or use a mapping
    /// which is still there. Returns region, offset of the piece and address in linear memory.
    fn map(
        &mut self,
        linear: MemoryId,
        storage: &std::sync::Arc<Storage>,
        file_off: u64,
        len: u32,
        write: bool,
    ) -> Result<(usize, u32, u32), test::shm::exchange::Error> {
        use test::shm::exchange::Error;
        self.uses += 1;
        let base = linear.0.cast::<u8>().cast_mut();
        let regions = self.regions.get_mut(&linear).ok_or(Error::NoStorage)?;
        if let Some(limit) = self.read_limit.filter(|_| !write) {
            let reading = (regions.iter().flat_map(|r| &r.used))
                .filter(|p| p.attached && !p.writing)
                .count();
            // not `no-storage`, more storage doesn't help
            if reading >= limit {
                return Err(Error::Busy);
            }
        }
        for (index, region) in regions.iter_mut().enumerate() {
            let idle = region.used.iter_mut().find(|p| {
                !p.attached
                    && std::ptr::eq(p.storage.as_ptr(), std::sync::Arc::as_ptr(storage))
                    && p.file_off <= file_off
                    && file_off + len as u64 <= p.file_off + p.len as u64
                    && (p.write || !write)
            });
            if let Some(piece) = idle {
                piece.attached = true;
                piece.writing = write;
                piece.last_use = self.uses;
                let addr = region.addr + piece.off + (file_off - piece.file_off) as u32;
                return Ok((index, piece.off, addr));
            }
        }
        let (index, off) = loop {
            let room = (regions.iter().enumerate())
                .find_map(|(index, region)| Some((index, region.find_room(base, len)?)));
            if let Some(room) = room {
                break room;
            }
            // remove the oldest unused mapping
            let oldest = (regions.iter().enumerate())
                .flat_map(|(r, region)| region.used.iter().enumerate().map(move |(i, p)| (r, i, p)))
                .filter(|(_, _, p)| !p.attached)
                .min_by_key(|(_, _, p)| p.last_use)
                .map(|(r, i, _)| (r, i));
            let (r, i) = oldest.ok_or(Error::NoStorage)?;
            regions[r].unmap(base, i);
        };
        let region = &mut regions[index];
        let prot = if write {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        let target = unsafe { base.byte_add(region.addr as usize + off as usize) };
        let addr = unsafe {
            libc::mmap(
                target.cast(),
                len as usize,
                prot,
                libc::MAP_SHARED | libc::MAP_FIXED,
                storage.file,
                file_off as i64,
            )
        };
        if addr != target.cast() {
            return Err(Error::Internal);
        }
        region.used.push(Piece {
            off,
            len,
            storage: std::sync::Arc::downgrade(storage),
            file_off,
            write,
            attached: true,
            writing: write,
            last_use: self.uses,
        });
        Ok((index, off, region.addr + off))
    }

    fn detach(&mut self, att: &Attached) {
        let keep = match &mut self.mode {
            DetachMode::Strict => false,
            DetachMode::Keep => true,
            DetachMode::Alternate(keep) => {
                *keep = !*keep;
                *keep
            }
        };
        let region = &mut self.regions.get_mut(&att.linear).unwrap()[att.region];
        let index = (region.used.iter().position(|p| p.off == att.region_off)).unwrap();
        // a neighbor in the same page can be leased meanwhile
        let piece = &region.used[index];
        let exposed = self.protect_leases
            && piece.write
            && (piece.storage.upgrade()).is_some_and(|s| s.has_lease(piece.file_off, piece.len));
        if keep && !exposed {
            region.used[index].attached = false;
        } else {
            region.unmap(att.linear.0.cast::<u8>().cast_mut(), index);
        }
    }

    /// Somebody attaches a block. If the contents are from a different component then it has handed
    /// over the block, and `valid` tells whether this includes the contents. This doesn't apply to
    /// leases, see `protect`.
    fn take_over(&mut self, block: &MyMemoryInner, me: MemoryId, write: bool) {
        let (start, end) = (block.offset, block.offset + block.size as u64);
        let valid = block.valid.load(std::sync::atomic::Ordering::Relaxed);
        let others = block.storage.written_by_others(start, end, me);
        if !others.is_empty() {
            // a reader only gets the pages with valid bytes, and `clear_rest` did the last one
            if write && self.clear_handover {
                for (from, to) in others.iter() {
                    let from = (*from).max(start + valid as u64);
                    if from < *to {
                        // Safety: this range is locked for the component attaching it
                        unsafe { block.storage.contents(from, (to - from) as usize) }.fill(0);
                    }
                }
            }
            self.protect(&block.storage, start, block.size, Some(me), write);
        }
        if write {
            block.storage.set_writer(start, end, me);
        }
    }

    /// These bytes got leased or belong to somebody else: remove all writable mappings of their pages,
    /// so that the contents don't depend on the behaviour of a former writer. An attachment for
    /// writing (of a neighbor in the same page) has to stay, `detach` removes it.
    /// - `except`: the new owner
    /// - `readers`: also remove unused mappings for reading
    fn protect(
        &mut self,
        storage: &std::sync::Arc<Storage>,
        start: u64,
        size: u32,
        except: Option<MemoryId>,
        readers: bool,
    ) {
        if !self.protect_leases {
            return;
        }
        for (linear, regions) in self.regions.iter_mut() {
            if Some(*linear) == except {
                continue;
            }
            let base = linear.0.cast::<u8>().cast_mut();
            for region in regions.iter_mut() {
                for i in (0..region.used.len()).rev() {
                    let piece = &mut region.used[i];
                    let end = piece.file_off + piece.len as u64;
                    let affected = piece.write || readers && !piece.attached;
                    if !affected
                        || piece.writing && piece.attached
                        || !std::ptr::eq(piece.storage.as_ptr(), std::sync::Arc::as_ptr(storage))
                        || !same_pages(piece.file_off, end, start, start + size as u64)
                    {
                        continue;
                    }
                    if piece.attached {
                        // in use by a reader
                        let addr = region.addr as usize + piece.off as usize;
                        let res = unsafe {
                            let addr = base.byte_add(addr).cast();
                            libc::mprotect(addr, piece.len as usize, libc::PROT_READ)
                        };
                        assert_eq!(res, 0);
                        piece.write = false;
                    } else {
                        region.unmap(base, i);
                    }
                }
            }
        }
    }

    /// free the memory of blocks which don't exist any longer
    fn remove_stale(&mut self) {
        for (linear, regions) in self.regions.iter_mut() {
            for region in regions.iter_mut() {
                for i in (0..region.used.len()).rev() {
                    if region.used[i].storage.strong_count() == 0 {
                        region.unmap(linear.0.cast::<u8>().cast_mut(), i);
                    }
                }
            }
        }
    }
}

/// The address of a linear memory, so this identifies a component
#[derive(Copy, Clone, Eq, Hash, PartialEq)]
struct MemoryId(*const ());

unsafe impl Send for MemoryId {}

trait GetBuffers {
    fn get_buffers(&mut self) -> &mut Buffers;
}

/// What happens to the mapping at `detach`. Guests can't tell the difference (except for the
/// speed) as long as they don't access memory which isn't attached.
#[derive(Copy, Clone, PartialEq)]
enum DetachMode {
    /// remove it, a guest can't access the block any longer
    Strict,
    /// keep it for the next `attach`, only the locks prevent conflicts
    Keep,
    /// switch between the two each time
    Alternate(bool),
}

/// The mappings of all guests
struct Buffers {
    regions: HashMap<MemoryId, Vec<Mapping>>,
    mode: DetachMode,
    /// `lease` and handing over a block remove writable mappings, whatever `mode` says
    protect_leases: bool,
    /// a new owner can't see what somebody else has left behind the valid bytes
    clear_handover: bool,
    /// how many blocks each guest (linear memory) can attach for reading at the same time
    read_limit: Option<usize>,
    /// an owner waiting for its block gets it back if the leases aren't attached
    withdraw_leases: bool,
    /// `detach-checked` looks at the contents
    check_contents: bool,
    uses: u64,
}

struct HostState {
    ctx: WasiCtx,
    table: ResourceTable,
    buffers: Buffers,
}

impl HostState {
    fn new(buffers: Buffers) -> Self {
        let mut builder = WasiCtxBuilder::new();
        builder.inherit_stdio();
        Self {
            ctx: builder.build(),
            table: Default::default(),
            buffers,
        }
    }
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl IoView for HostState {
    fn table(&mut self) -> &mut ResourceTable {
        &mut self.table
    }
}

impl GetBuffers for HostState {
    fn get_buffers(&mut self) -> &mut Buffers {
        &mut self.buffers
    }
}

struct SendMemory<T>(*mut T);

unsafe impl<T> Send for SendMemory<T> {}

mod myshm {
    use std::sync::atomic::Ordering;

    use crate::{
        page_size, Attached, Buffers, DetachMode, GetBuffers, Handle, Kind, MemoryId, MyLease,
        MyMemoryInner,
    };

    use super::test::shm::exchange::{AttachOptions, BlockLayout, Bytes, Error, MemoryArea};
    use super::{MyAddress, MyMemory, SendMemory};
    use std::future::Future;
    use std::pin::Pin;
    use wasmtime::component::{Accessor, Lower};
    use wasmtime::{
        component::{
            __internal::{
                CanonicalAbiInfo, InstanceType, InterfaceType, LiftContext, LowerContext,
            },
            ComponentType, Lift, Resource, ResourceType,
        },
        StoreContextMut,
    };
    use wasmtime_wasi::WasiView;
    use wasmtime_wasi_io::IoView;

    // Hack: We wrap this type to remember the pointer to the linear memory from the lifting
    struct Wrapped<R: 'static> {
        inner: Resource<R>,
        linear: SendMemory<u8>,
    }

    unsafe impl<R: 'static> ComponentType for Wrapped<R> {
        type Lower = <Resource<R> as ComponentType>::Lower;
        const ABI: CanonicalAbiInfo = <Resource<R> as ComponentType>::ABI;
        fn typecheck(ty: &InterfaceType, types: &InstanceType<'_>) -> wasmtime::Result<()> {
            <Resource<R> as ComponentType>::typecheck(ty, types)
        }
    }

    unsafe impl<R: 'static> Lift for Wrapped<R> {
        fn linear_lift_from_flat(
            cx: &mut LiftContext<'_>,
            ty: InterfaceType,
            src: &Self::Lower,
        ) -> wasmtime::Result<Self> {
            let linear = SendMemory(cx.memory().as_ptr().cast_mut());
            <Resource<R> as Lift>::linear_lift_from_flat(cx, ty, src)
                .map(|inner| Wrapped { inner, linear })
        }

        fn linear_lift_from_memory(
            cx: &mut LiftContext<'_>,
            ty: InterfaceType,
            bytes: &[u8],
        ) -> wasmtime::Result<Self> {
            let linear = SendMemory(cx.memory().as_ptr().cast_mut());
            <Resource<R> as Lift>::linear_lift_from_memory(cx, ty, bytes)
                .map(|inner| Wrapped { inner, linear })
        }
    }

    unsafe impl<R> Sync for Wrapped<R> {}

    struct WrappedArea {
        addr: u32,
        size: Bytes,
        linear: SendMemory<u8>,
    }

    /// the host writes to (or maps at) this area, so it has to be inside of the linear memory
    fn check_bounds(cx: &mut LiftContext<'_>, addr: u32, size: u32) -> wasmtime::Result<()> {
        if addr as u64 + size as u64 > cx.memory().len() as u64 {
            wasmtime::bail!("memory-area exceeds the linear memory");
        }
        Ok(())
    }

    #[derive(Copy, Clone)]
    struct AreaLower {
        addr: wasmtime::ValRaw,
        size: wasmtime::ValRaw,
    }

    unsafe impl ComponentType for WrappedArea {
        type Lower = AreaLower;
        const ABI: CanonicalAbiInfo = <MemoryArea as ComponentType>::ABI;
        fn typecheck(ty: &InterfaceType, types: &InstanceType<'_>) -> wasmtime::Result<()> {
            <MemoryArea as ComponentType>::typecheck(ty, types)
        }
    }

    unsafe impl Lift for WrappedArea {
        fn linear_lift_from_flat(
            cx: &mut LiftContext<'_>,
            _ty: InterfaceType,
            src: &Self::Lower,
        ) -> wasmtime::Result<Self> {
            // if !cx.options.has_memory() {
            //     dbg!(cx.instance_mut().component().get_export(None, "memory"));
            //     anyhow::bail!("WrappedArea without memory")
            // }
            let linear = cx.memory().as_ptr().cast_mut();
            let addr = u32::linear_lift_from_flat(cx, InterfaceType::U32, &src.addr)?;
            let size = u32::linear_lift_from_flat(cx, InterfaceType::U32, &src.size)?;
            check_bounds(cx, addr, size)?;
            Ok(WrappedArea {
                addr,
                size,
                linear: SendMemory(linear),
            })
        }

        fn linear_lift_from_memory(
            cx: &mut LiftContext<'_>,
            _ty: InterfaceType,
            bytes: &[u8],
        ) -> wasmtime::Result<Self> {
            let linear = cx.memory().as_ptr().cast_mut();
            let addr = u32::linear_lift_from_memory(cx, InterfaceType::U32, &bytes[0..4])?;
            let size = u32::linear_lift_from_memory(cx, InterfaceType::U32, &bytes[4..8])?;
            check_bounds(cx, addr, size)?;
            Ok(WrappedArea {
                addr,
                size,
                linear: SendMemory(linear),
            })
        }
    }

    unsafe impl Lower for WrappedArea {
        fn linear_lower_to_flat<T>(
            &self,
            _cx: &mut LowerContext<'_, T>,
            _ty: InterfaceType,
            _dst: &mut std::mem::MaybeUninit<Self::Lower>,
        ) -> wasmtime::Result<()> {
            todo!()
        }

        fn linear_lower_to_memory<T>(
            &self,
            cx: &mut LowerContext<'_, T>,
            _ty: InterfaceType,
            offset: usize,
        ) -> wasmtime::Result<()> {
            u32::linear_lower_to_memory(&self.addr, cx, InterfaceType::U32, offset)?;
            u32::linear_lower_to_memory(&self.size, cx, InterfaceType::U32, offset + 4)?;
            Ok(())
        }
    }

    unsafe impl Sync for WrappedArea {}

    fn new<T: WasiView + IoView>(
        mut ctx: StoreContextMut<'_, T>,
        (size,): (u32,),
    ) -> wasmtime::Result<(Resource<MyMemory>,)> {
        let view = ctx.data_mut();
        let block = MyMemory::new(std::sync::Arc::new(MyMemoryInner::new(size)));
        Ok((view.table().push(block)?,))
    }

    /// undo one attachment
    fn release(buffers: &mut Buffers, inner: &MyMemoryInner, att: Attached, valid: u32) {
        buffers.detach(&att);
        if att.write {
            let valid = valid.min(inner.size);
            inner.valid.store(valid, Ordering::Relaxed);
            // before others can access it
            inner.storage.clear_rest(inner.offset, valid, inner.size);
        }
        inner.storage.unlock(att.lock);
    }

    fn dtor<T: WasiView + IoView + GetBuffers, R: Handle>(
        mut ctx: StoreContextMut<'_, T>,
        objid: u32,
    ) -> wasmtime::Result<()> {
        let view = ctx.data_mut();
        let objid = Resource::<R>::new_own(objid);
        let handle = view.table().delete(objid).unwrap();
        let obj = handle.memory();
        // a dropped handle detaches what it still has attached
        let pending: Vec<Attached> = obj.attached.lock().unwrap().drain(..).collect();
        for att in pending {
            release(view.get_buffers(), &obj.inner, att, 0);
        }
        if obj.inner.handles.fetch_sub(1, Ordering::Relaxed) == 1 {
            // perhaps only leases are left, `released` can withdraw them
            obj.inner.storage.released.notify_waiters();
        }
        drop(handle);
        view.get_buffers().remove_stale();
        Ok(())
    }

    /// The common part of both types of handles
    fn access(
        buffers: &mut Buffers,
        obj: &MyMemory,
        linear: SendMemory<u8>,
        write: bool,
    ) -> Result<WrappedArea, Error> {
        let inner = &obj.inner;
        if inner.withdrawn() {
            return Err(Error::Empty);
        }
        if inner.is_divided() {
            return Err(Error::Busy);
        }
        // rw is exclusive, ro is shared
        let lock = (inner.storage)
            .lock(inner.offset, inner.size, write, false)
            .ok_or(Error::Busy)?;
        let unlock = |e| {
            inner.storage.unlock(lock);
            Err(e)
        };
        let size = match write {
            true => inner.size,
            // the remaining pages could contain something else
            false => inner.valid.load(Ordering::Relaxed),
        };
        if !write && size == 0 {
            return unlock(Error::Empty);
        }
        let linear_id = MemoryId(linear.0.cast());
        if !matches!(inner.kind, Kind::Lease(_)) {
            buffers.take_over(inner, linear_id, write);
        }
        // Map the file from the page boundary at or below our start and cover start..start+size.
        // The bytes around an unaligned partition in these pages become visible as well
        // ("leak neighbors"), the returned address points to our start.
        let interior = inner.interior();
        let map_len = (interior + size as u64).next_multiple_of(page_size());
        let file_off = inner.offset - interior;
        let mapped = buffers.map(linear_id, &inner.storage, file_off, map_len as u32, write);
        let (region, region_off, addr) = match mapped {
            Ok(mapped) => mapped,
            Err(e) => return unlock(e),
        };
        obj.attached.lock().unwrap().push(Attached {
            linear: linear_id,
            region,
            region_off,
            lock,
            write,
        });
        Ok(WrappedArea {
            addr: addr + interior as u32,
            size,
            linear,
        })
    }

    fn attach<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (block, flags): (Wrapped<MyMemory>, AttachOptions),
    ) -> wasmtime::Result<(Result<WrappedArea, Error>,)> {
        let view = ctx.data_mut();
        let obj = view.table().get(&block.inner).unwrap().clone();
        let write = flags.contains(AttachOptions::WRITE);
        Ok((access(view.get_buffers(), &obj, block.linear, write),))
    }

    fn attach_lease<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (lease,): (Wrapped<MyLease>,),
    ) -> wasmtime::Result<(Result<WrappedArea, Error>,)> {
        let view = ctx.data_mut();
        let obj = view.table().get(&lease.inner).unwrap().0.clone();
        Ok((access(view.get_buffers(), &obj, lease.linear, false),))
    }

    fn detach<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (objid, consumed): (Resource<MyMemory>, u32),
    ) -> wasmtime::Result<()> {
        let view = ctx.data_mut();
        let obj = view.table().get(&objid).unwrap().clone();
        let att = obj.attached.lock().unwrap().pop();
        if let Some(att) = att {
            release(view.get_buffers(), &obj.inner, att, consumed);
        }
        Ok(())
    }

    fn detach_lease<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (objid,): (Resource<MyLease>,),
    ) -> wasmtime::Result<()> {
        let view = ctx.data_mut();
        let obj = view.table().get(&objid).unwrap().0.clone();
        let att = obj.attached.lock().unwrap().pop();
        if let Some(att) = att {
            release(view.get_buffers(), &obj.inner, att, 0);
        }
        Ok(())
    }

    fn clear<T: WasiView + IoView>(
        mut ctx: StoreContextMut<'_, T>,
        (objid,): (Resource<MyMemory>,),
    ) -> wasmtime::Result<(Result<(), Error>,)> {
        let inner = &ctx.data_mut().table().get(&objid).unwrap().inner;
        if inner.is_divided() || inner.storage.is_locked(inner.offset, inner.size) {
            return Ok((Err(Error::Busy),));
        }
        // the bytes are still there for the same component, see `take_over`
        inner.valid.store(0, Ordering::Relaxed);
        Ok((Ok(()),))
    }

    fn detach_checked<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (objid, consumed, schema): (Resource<MyMemory>, u32, Vec<u8>),
    ) -> wasmtime::Result<(Result<(), Error>,)> {
        let view = ctx.data_mut();
        let obj = view.table().get(&objid).unwrap().clone();
        let Some(att) = obj.attached.lock().unwrap().pop() else {
            return Ok((Err(Error::ReadOnly),));
        };
        let (inner, write) = (&obj.inner, att.write);
        release(view.get_buffers(), inner, att, consumed);
        if !write {
            return Ok((Err(Error::ReadOnly),));
        }
        if !view.get_buffers().check_contents {
            return Ok((Ok(()),));
        }
        let valid = inner.valid.load(Ordering::Relaxed);
        // A mapping which `detach` has kept could change the contents after the check, `lease`
        // would be too late to remove it
        view.get_buffers()
            .protect(&inner.storage, inner.offset, valid, None, false);
        if inner.storage.check(inner.offset, valid, schema)? {
            Ok((Ok(()),))
        } else {
            inner.valid.store(0, Ordering::Relaxed);
            Ok((Err(Error::Invalid),))
        }
    }

    fn is_checked<T: WasiView + IoView, R: Handle>(
        mut ctx: StoreContextMut<'_, T>,
        (objid, schema): (Resource<R>, Vec<u8>),
    ) -> wasmtime::Result<(bool,)> {
        let inner = &ctx.data_mut().table().get(&objid).unwrap().memory().inner;
        let valid = inner.valid.load(Ordering::Relaxed);
        let checked = !inner.withdrawn() && inner.storage.is_checked(inner.offset, valid, &schema);
        Ok((checked,))
    }

    fn minimum_size<T: WasiView + IoView, R: Handle>(
        mut ctx: StoreContextMut<'_, T>,
        (objid,): (Resource<R>,),
    ) -> wasmtime::Result<(u32,)> {
        let view = ctx.data_mut();
        let obj = view.table().get(&objid).unwrap().memory();
        // interior offset of a partition + alignment and rounding slack
        Ok((obj.inner.size + obj.inner.interior() as u32 + 2 * page_size() as u32,))
    }

    fn optimum_size<T: WasiView>(
        _ctx: StoreContextMut<'_, T>,
        (count, size): (u32, u32),
    ) -> wasmtime::Result<(u32,)> {
        let pagesize = page_size() as u32;
        // each attachment may start anywhere inside of a page and is rounded up to pages,
        // plus the alignment of the start of the region
        Ok((count * (size + 2 * pagesize) + pagesize,))
    }

    fn add_storage<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (area,): (WrappedArea,),
    ) -> wasmtime::Result<(Result<(), Error>,)> {
        let view = ctx.data_mut();
        let buffers = view.get_buffers();
        let pagesize = page_size() as u32;
        if area.size < 2 * pagesize {
            return Ok((Err(Error::WrongSize),));
        }
        let mapping = super::Mapping {
            addr: area.addr,
            size: area.size,
            used: Vec::new(),
        };
        buffers
            .regions
            .entry(MemoryId(area.linear.0.cast()))
            .or_default()
            .push(mapping);
        Ok((Ok(()),))
    }

    fn create_partition<T: WasiView + IoView>(
        mut ctx: StoreContextMut<'_, T>,
        (objid, start, size): (Resource<MyMemory>, u32, u32),
    ) -> wasmtime::Result<(Result<Resource<MyMemory>, Error>,)> {
        let view = ctx.data_mut();
        let parent = std::sync::Arc::clone(&view.table().get(&objid).unwrap().inner);
        let end = start as u64 + size as u64;
        if size == 0 || end > parent.size as u64 {
            return Ok((Err(Error::OutOfRange),));
        }
        // check and register under one lock
        let mut list = parent.partitions.lock().unwrap();
        if list.iter().any(|&(s, n)| start < s + n && s < end as u32) {
            return Ok((Err(Error::Overlap),));
        }
        // exclusive: neither attached by the parent nor leased
        if (parent.storage).is_locked(parent.offset + start as u64, size) {
            return Ok((Err(Error::Busy),));
        }
        list.push((start, size));
        drop(list);
        let inner = MyMemoryInner {
            storage: std::sync::Arc::clone(&parent.storage),
            offset: parent.offset + start as u64,
            size,
            valid: (parent.valid.load(Ordering::Relaxed))
                .saturating_sub(start)
                .min(size)
                .into(),
            kind: Kind::Partition { parent, start },
            partitions: Default::default(),
            handles: Default::default(),
        };
        let res = view.table().push(MyMemory::derived(inner))?;
        Ok((Ok(res),))
    }

    /// A new lease of a part of the valid bytes, `parent` is a block or another lease
    fn new_lease(
        buffers: &mut Buffers,
        parent: std::sync::Arc<MyMemoryInner>,
        start: u32,
        size: u32,
    ) -> Result<MyLease, Error> {
        if parent.withdrawn() {
            return Err(Error::Empty);
        }
        if parent.is_divided() {
            return Err(Error::Busy);
        }
        // nobody can write to this range from here on
        let offset = parent.offset + start as u64;
        let lock = (parent.storage)
            .lock(offset, size.max(1), false, true)
            .ok_or(Error::Busy)?;
        if size == 0 {
            parent.storage.unlock(lock);
            return Err(Error::Empty);
        }
        buffers.protect(&parent.storage, offset, size, None, false);
        Ok(MyLease(MyMemory::derived(MyMemoryInner {
            storage: std::sync::Arc::clone(&parent.storage),
            offset,
            size,
            valid: size.into(),
            kind: Kind::Lease(Some((parent, lock)).into()),
            partitions: Default::default(),
            handles: Default::default(),
        })))
    }

    fn lease<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (objid,): (Resource<MyMemory>,),
    ) -> wasmtime::Result<(Result<Resource<MyLease>, Error>,)> {
        let view = ctx.data_mut();
        let parent = std::sync::Arc::clone(&view.table().get(&objid).unwrap().inner);
        let size = parent.valid.load(Ordering::Relaxed);
        Ok((match new_lease(view.get_buffers(), parent, 0, size) {
            Ok(lease) => Ok(view.table().push(lease)?),
            Err(e) => Err(e),
        },))
    }

    fn lease_partition<T: WasiView + IoView + GetBuffers>(
        mut ctx: StoreContextMut<'_, T>,
        (objid, start, size): (Resource<MyLease>, u32, u32),
    ) -> wasmtime::Result<(Result<Resource<MyLease>, Error>,)> {
        let view = ctx.data_mut();
        let parent = std::sync::Arc::clone(&view.table().get(&objid).unwrap().0.inner);
        if size == 0 || start as u64 + size as u64 > parent.size as u64 {
            return Ok((Err(Error::OutOfRange),));
        }
        Ok((match new_lease(view.get_buffers(), parent, start, size) {
            Ok(lease) => Ok(view.table().push(lease)?),
            Err(e) => Err(e),
        },))
    }

    fn released<T: WasiView + IoView + GetBuffers>(
        accessor: &Accessor<T>,
        (objid,): (Resource<MyMemory>,),
    ) -> Pin<Box<dyn Future<Output = wasmtime::Result<()>> + Send + '_>> {
        Box::pin(async move {
            let (inner, withdraw) = accessor.with(|mut access| {
                let view = access.data_mut();
                let withdraw = view.get_buffers().withdraw_leases;
                (view.table().get(&objid)).map(|m| (std::sync::Arc::clone(&m.inner), withdraw))
            })?;
            loop {
                // before the check, so that nothing gets missed
                let changed = inner.storage.released.notified();
                if withdraw {
                    inner.withdraw_leases();
                }
                if !inner.is_divided() && !inner.storage.is_locked(inner.offset, inner.size) {
                    return Ok(());
                }
                changed.await;
            }
        })
    }

    fn layout<T: WasiView + IoView + GetBuffers, R: Handle>(
        mut ctx: StoreContextMut<'_, T>,
        (objid,): (Resource<R>,),
    ) -> wasmtime::Result<(BlockLayout,)> {
        /// up to this size changing the mapping takes longer than copying, see DESIGN.md
        const COPY_LIMIT: u32 = 65536;
        let buffers = ctx.data_mut().get_buffers();
        let keep = buffers.mode != DetachMode::Strict;
        let can_attach = buffers.read_limit != Some(0);
        let inner = &ctx.data_mut().table().get(&objid).unwrap().memory().inner;
        let valid = match inner.withdrawn() {
            true => 0,
            false => inner.valid.load(Ordering::Relaxed),
        };
        Ok((BlockLayout {
            size: inner.size,
            valid,
            prefer_attach: can_attach && (keep || valid > COPY_LIMIT),
            // start of the file: 8, otherwise the lowest bit of the offset
            alignment: 1 << inner.offset.trailing_zeros().min(3),
        },))
    }

    fn read<T: WasiView + IoView, R: Handle>(
        mut ctx: StoreContextMut<'_, T>,
        (objid, dest): (Resource<R>, WrappedArea),
    ) -> wasmtime::Result<(Result<(), Error>,)> {
        let handle = ctx.data_mut().table().get(&objid).unwrap();
        let inner = std::sync::Arc::clone(&handle.memory().inner);
        if inner.withdrawn() {
            return Ok((Err(Error::Empty),));
        }
        if inner.is_divided() {
            return Ok((Err(Error::Busy),));
        }
        let Some(lock) = inner.storage.lock(inner.offset, inner.size, false, false) else {
            return Ok((Err(Error::Busy),));
        };
        let valid = inner.valid.load(Ordering::Relaxed);
        if valid == 0 || dest.size < valid {
            inner.storage.unlock(lock);
            let error = match valid {
                0 => Error::Empty,
                _ => Error::WrongSize,
            };
            return Ok((Err(error),));
        }
        // Linux: coherent with the shared mappings of the file.
        // The area is inside of the linear memory, see `check_bounds`
        let mut done = 0usize;
        while done < valid as usize {
            let count = unsafe {
                libc::pread(
                    inner.storage.file,
                    dest.linear.0.add(dest.addr as usize + done).cast(),
                    valid as usize - done,
                    (inner.offset + done as u64) as i64,
                )
            };
            if count <= 0 {
                break;
            }
            done += count as usize;
        }
        inner.storage.unlock(lock);
        if done < valid as usize {
            return Ok((Err(Error::Internal),));
        }
        Ok((Ok(()),))
    }

    fn clone_lease<T: WasiView + IoView>(
        mut ctx: StoreContextMut<'_, T>,
        (objid,): (Resource<MyLease>,),
    ) -> wasmtime::Result<(Resource<MyLease>,)> {
        let view = ctx.data_mut();
        let obj = view.table().get(&objid).unwrap();
        // the same lease, but with its own attachments
        let obj2 = MyLease(MyMemory::new(std::sync::Arc::clone(&obj.0.inner)));
        let res = view.table().push(obj2)?;
        Ok((res,))
    }

    // an address is just an offset into the guest's own linear memory and owns nothing,
    // so dropping its handle has nothing to release
    fn ignore<T: WasiView>(_ctx: StoreContextMut<'_, T>, _obj: u32) -> wasmtime::Result<()> {
        Ok(())
    }

    pub(crate) fn add_to_linker<T: WasiView + IoView + GetBuffers + 'static>(
        l: &mut wasmtime::component::Linker<T>,
    ) -> wasmtime::Result<()> {
        let mut root = l.root();
        let mut shm = root.instance("test:shm/exchange")?;
        shm.resource("address", ResourceType::host::<MyAddress>(), ignore::<T>)?;
        let (block, lease) = (
            ResourceType::host::<MyMemory>(),
            ResourceType::host::<MyLease>(),
        );
        shm.resource("memory-block", block, dtor::<T, MyMemory>)?;
        shm.resource("lease", lease, dtor::<T, MyLease>)?;
        shm.func_wrap("[constructor]memory-block", new::<T>)?;
        shm.func_wrap("[method]memory-block.attach", attach::<T>)?;
        shm.func_wrap("[method]memory-block.detach", detach::<T>)?;
        shm.func_wrap("[method]memory-block.detach-checked", detach_checked::<T>)?;
        shm.func_wrap("[method]memory-block.is-checked", is_checked::<T, MyMemory>)?;
        shm.func_wrap("[method]memory-block.clear", clear::<T>)?;
        shm.func_wrap(
            "[method]memory-block.minimum-size",
            minimum_size::<T, MyMemory>,
        )?;
        shm.func_wrap(
            "[method]memory-block.create-partition",
            create_partition::<T>,
        )?;
        shm.func_wrap("[method]memory-block.lease", self::lease::<T>)?;
        shm.func_wrap_concurrent("[method]memory-block.released", released::<T>)?;
        shm.func_wrap("[method]memory-block.layout", layout::<T, MyMemory>)?;
        shm.func_wrap("[method]memory-block.read", read::<T, MyMemory>)?;
        shm.func_wrap("[static]memory-block.optimum-size", optimum_size::<T>)?;
        shm.func_wrap("[static]memory-block.add-storage", add_storage::<T>)?;
        shm.func_wrap("[method]lease.clone", clone_lease::<T>)?;
        shm.func_wrap("[method]lease.attach", attach_lease::<T>)?;
        shm.func_wrap("[method]lease.detach", detach_lease::<T>)?;
        shm.func_wrap("[method]lease.read", read::<T, MyLease>)?;
        shm.func_wrap("[method]lease.create-partition", lease_partition::<T>)?;
        shm.func_wrap("[method]lease.is-checked", is_checked::<T, MyLease>)?;
        shm.func_wrap("[method]lease.minimum-size", minimum_size::<T, MyLease>)?;
        shm.func_wrap("[method]lease.layout", layout::<T, MyLease>)?;
        Ok(())
    }
}

fn main() -> anyhow::Result<()> {
    let future = async move {
        let mut config = Config::new();
        config
            //.async_support(true)
            .wasm_component_model(true)
            .wasm_component_model_async(true)
            // used by the C library of wasi-sdk for wasm32-wasip3
            .wasm_component_model_threading(true)
            // types which can be part of an interface, their contents are passed in shared memory
            .wasm_component_model_map(true)
            .wasm_component_model_fixed_length_lists(true);

        let engine = Engine::new(&config)?;
        // the composed component to run, see README
        let mut wasm_module_path = "combined.wasm".to_string();
        let mut buffers = Buffers {
            regions: HashMap::new(),
            mode: DetachMode::Strict,
            protect_leases: false,
            clear_handover: true,
            read_limit: None,
            withdraw_leases: false,
            check_contents: true,
            uses: 0,
        };
        for arg in std::env::args().skip(1) {
            match arg.as_str() {
                "--detach=strict" => buffers.mode = DetachMode::Strict,
                "--detach=keep" => buffers.mode = DetachMode::Keep,
                "--detach=alternate" => buffers.mode = DetachMode::Alternate(false),
                "--lease=trust" => buffers.protect_leases = false,
                "--lease=protect" => buffers.protect_leases = true,
                "--handover=clear" => buffers.clear_handover = true,
                "--handover=trust" => buffers.clear_handover = false,
                "--withdraw-leases" => buffers.withdraw_leases = true,
                "--check=writer" => buffers.check_contents = true,
                "--check=off" => buffers.check_contents = false,
                option if option.starts_with("--read-limit=") => {
                    buffers.read_limit = Some(option["--read-limit=".len()..].parse()?)
                }
                option if option.starts_with("--") => anyhow::bail!("unknown option {option}"),
                _ => wasm_module_path = arg,
            }
        }
        let state = HostState::new(buffers);
        let mut store = Store::new(&engine, state);
        let component = Component::from_file(&engine, &wasm_module_path)
            .map_err(|e| e.context(format!("loading {wasm_module_path}")))?;

        let mut linker = Linker::new(&engine);
        myshm::add_to_linker(&mut linker)?;
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        wasmtime_wasi::p3::add_to_linker(&mut linker)?;

        let instance = linker.instantiate_async(&mut store, &component).await?;
        // prefer an asynchronous WASI 0.3 wasi:cli/run export, fall back to the synchronous 0.2 one
        let is_p3 = component
            .component_type()
            .exports(&engine)
            .any(|(name, _)| name.starts_with("wasi:cli/run@0.3"));
        if is_p3 {
            let command = wasmtime_wasi::p3::bindings::Command::new(&mut store, &instance)?;
            store
                .run_concurrent(async move |accessor| {
                    command.wasi_cli_run().call_run(accessor).await
                })
                .await??
                .map_err(|_e| anyhow::Error::msg("fail?"))?;
        } else {
            let command = Command::new(&mut store, &instance)?;
            command
                .wasi_cli_run()
                .call_run(&mut store)
                .await?
                .map_err(|_e| anyhow::Error::msg("fail?"))?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    let _res = runtime.block_on(future)?;

    Ok(())
}
