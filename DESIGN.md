# Design: shared memory blocks for the component model

This document collects the ideas behind the prototype: the semantics of memory
blocks, how they could map to WIT and the canonical ABI, and how they relate to
the other proposals for avoiding copies. For an introduction and the build
instructions see the [README](README.md).

## More high-level description 

- Shared memory objects are managed by the host and map to a resource handle.
- The guest can pass a region of its *linear* *memory* to the host for 
  mapping shared memory objects into its address space.
  - Due to page size limitations the needed address space might be larger,
    e.g. rounded up to a *page* *boundary* at both ends, so the guest should ask
    the necessary allocation amount for a specific mapped size
  - The host is free to answer zero to the allocation request and use a 
    fixed valid address, e.g. because an embedded CPU might only feature a
    memory protection unit (*MPU*), not a memory management unit (MMU)
- A write attachment receives the amount of unconsumed bytes from the last detach
  (publish) and communicates the amount of *valid* bytes at detach.
  - A read attachment receives the amount of valid bytes, the detach communicates
    the amount of *consumed* bytes (always zero for shared attach).
  - This enables defined *ownership* transfers via shared memory
- As exclusive attachment for write and shared attachment for read are
  managed by the host, the host can *emulate* missing mmap capabilities by 
  copying into and out of the linear memory at attach/detach time.
- For *performance* reasons the host can decide to map a larger portion of
  shared memory simultaneously into multiple guests and then only communicate
  address sections inside that region without changing the MMU. To well behaved
  guests the difference is not noticeable, ill-behaved guests aren't fully
  sandboxed and thus don't trap when accessing outside of the negotiated region.
- Another component can pass subregions into shared memory to other components.
  Thus, a guest component managing the allocation of shared memory is possible;
  the host is only providing the infrastructure not the logic. 
  - This includes directing DMA into these buffers using host primitives. Thus
    guest components can act as device drivers.

## Mapping to WIT (proposal)

- This is meant to enable transferring large objects across components with
  minimized copying overhead, e.g. images or tensors for WASI-NN.
- This should become another canonical option
- Short rule: Whenever linear memory is referenced, a shared memory handle 
  should be passed instead.
- Memory pointers in the canonical representation become shared memory handles.
  Size annotations are no longer necessary (list, string) because the buffer
  already has an associated size communicated at attach/detach time.
- Large input objects (beyond the flattened capacity) are passed in a shared
  memory buffer
- For output objects the caller provides a pre-allocated shared memory buffer
  as the last argument, which is lent exclusively for the duration of the call.
  The callee is free to return a different buffer, e.g. a newly allocated one if
  the buffer is too small, or existing data from somewhere else.
- Arguments and results are read-only for the receiver, and the storage remains
  the property of whoever allocated it, see
  [Leases](#leases-publishing-read-only-data).

### Argument flattening semantics (still sketchy idea)

- Each parameter should become its own memory block handle, if a bundle is
  intended simply place the parameters in a struct. This is undistinguishable for
  the normal canonical case, with shared memory it makes a difference.

## Leases: publishing read-only data

Data is passed on as a *lease*: `lease` publishes the valid bytes of a block, as
given to `detach` by the last writer, and returns a new handle to them.

- **Read-only and unchanging.** A lease can't be attached for writing, and while
  it exists nobody else can write to these bytes either: not through the
  original handle, a clone, a partition or the parent (`busy`). If the system allows it, the host can
  [withdraw a lease](#limiting-slow-subscribers) which isn't attached, using it is an error then.
- **The storage stays with its owner.** The receiver owns the handle, not the
  memory. The owner can write again after the last handle derived from the lease
  is dropped. This is the pub-sub model.
- **Publishing needs a detached block.** `lease` fails with `busy` while any part
  of the range is attached for writing, so there is no writable mapping left.
- **Receivers can pass it on**, by `clone`, `create-partition` or another
  `lease`, each of which keeps the bytes locked.

```mermaid
sequenceDiagram
    participant P as Producer (owns the storage)
    participant H as Host
    participant C as Consumer
    P->>H: attach(write), fill, detach(valid)
    P->>H: lease
    H-->>P: read-only handle
    P->>C: call or publish
    C->>H: attach or read
    P->>H: attach(write)
    H-->>P: busy
    P->>H: released (async)
    C->>H: detach, drop the handle
    H-->>P: released, the storage can be reused
```

A WIT `borrow` isn't sufficient for this: it can't be returned from a function,
and a subscriber needs the data longer than the call which delivered it. For
arguments a `borrow` of a lease is passed. The callee can `clone` it to keep the
data.

**Waiting.** `released` is an async function which returns once there is neither an
attachment, nor a lease, nor a partition left.

**Pools.** The pub-sub component is an example of a component managing memory.
`allocate` hands out a *partition* of a block in its pool, never the block itself.
Partitions can't overlap, and a lease keeps its partition alive. So
`create-partition` fails with `overlap` until the publisher and all subscribers
dropped their handles, and the pool needs no bookkeeping of its own. If all
blocks are in use `allocate` removes the oldest unread messages from the
[queues](#topics-streams-of-leases), then it waits for `released` of any block. `publish`
sends a lease, also of blocks which don't belong to the pool.

## Protected leases

Refusing `attach` isn't enough if the producer is faulty: with
[permanent mappings](#strict-or-permanent-mappings) it still has a writable mapping of the data it has
published. So at a protected boundary the host gives a stronger guarantee:

> `lease` leaves no writable mapping of the published bytes, whatever the detach mode is.

This is a decision of the system, not of the components. There is no new function, and correct
components don't notice it. In the runtime it is the option `--lease=protect` (default `trust`):

- `lease` removes the mappings the producer kept for its next `attach`, and makes a mapping read-only if
  the producer is still reading through it.
- A neighbor in the same page can be attached for writing while the data is published. This mapping
  can't be removed without disturbing the neighbor, it goes away at its `detach`. Until then the
  neighbor can reach the published bytes, so partitions which cross the boundary have to be page aligned.
- Readers keep their permanent mappings, only the writer pays.

A receiver which needs the data for longer keeps its lease, or a clone of it. The contents, and the result of
verifying them, stay valid until it drops the last one. If the host may [withdraw](#limiting-slow-subscribers) leases this is only
certain while it is attached.

[`examples/boundary`](examples/boundary/src/main.rs) plays a faulty producer which writes to its buffer after publishing
(`make run-boundary`). With `--detach=keep` alone the published data changes, with
`--lease=protect` it doesn't.

**Measurements** (`make bench`, optimized build, one Linux machine, median of three runs, µs). Attach, write
all of it, detach and lease, in brackets including one reader which attaches the lease and reads all of it:

| size | strict | permanent | permanent, protected leases |
| - | - | - | - |
| 64 B | 8.5 (16) | 0.9 (1.5) | 8.6 (9.0) |
| 4 KiB | 8.7 (17) | 1.1 (1.7) | 8.7 (9.3) |
| 64 KiB | 36 (52) | 3.0 (5.5) | 36 (37) |
| 256 KiB | 89 (125) | 8.8 (17) | 89 (92) |
| 1 MiB | 181 (266) | 32 (65) | 181 (202) |

The producer pays as much as with strict mappings, including a page fault for each page it writes. The more
readers there are, the more a protected lease saves compared to strict mappings. Keeping the
mapping and only changing its protection might avoid some of the page faults, this hasn't been tried.

## Limiting slow subscribers

A subscriber decides how long it keeps a message attached. So that a less critical or untrusted one can't use up
the pool of a publisher, the host limits how many blocks it can have attached for reading at the same time. In the
runtime this is the option `--read-limit=N` (default: no limit).

- At the limit `attach` fails with `busy`. The subscriber detaches an older block, copies the data with `read`, or
  loses this message. The publisher isn't involved.
- `read` keeps nothing attached, so it isn't limited. The generated code (`shared_memory` option) falls back to
  it by itself, except for partitions with an alignment below 8: a copy would be aligned differently, so this is
  an error. A limit of 0 means that a component can only copy.
- Code which calls `attach` directly has to handle `busy`. Most of the examples don't, and stop.
- Writing isn't limited, it is exclusive anyway.
- The host counts attachments for each linear memory, so neither clones nor partitions help to get around the limit.
  Attaching the same block twice counts twice.

**Leases which aren't attached** keep the buffer locked as well, and the host can't count them for each component,
because it doesn't see which component owns a handle. Instead it can withdraw them (option `--withdraw-leases`, default
off), but only when the writer needs a buffer:

- The request is `released`, called with write access to the block. `allocate` does this if no buffer of the pool is
  free, beginning with the one it handed out first. So nothing is withdrawn while there is a free
  buffer, and then only the oldest message which isn't attached.
- An attached block is never withdrawn, nobody loses memory they are using. The same is true for a buffer
  the publisher has allocated but not published yet. If the subscriber detaches its block while the writer
  waits, the writer gets it.
- Everything derived from the lease (clones, partitions, other leases) is withdrawn as well. Using it fails with
  `empty`, and `valid` is 0. It never shows the contents of the next message.
- `released` of a read-only handle withdraws nothing, so a subscriber can't take messages away from others.

A receiver which has verified data keeps it attached until it is done, or works on a copy. After `detach` the
next `attach` can fail, so code which attaches a lease again has to handle this. In generated code `Block::read` returns the error, but `Input::view`
panics. This matters only if the owner waits for a buffer while it is lent to a call.

With both options the pool can be planned: the sum of the limits of all subscribers, plus the buffers the
publisher needs for itself, and it never waits longer than that. One buffer more for each message which should survive
until the subscriber attaches it. Messages nobody has read yet are no problem even without these options, see
[queues](#topics-streams-of-leases).

[`examples/limit`](examples/limit/src/main.rs) has a pool of three buffers, and a subscriber which first keeps messages attached and then
collects them without attaching (`make run-limit`). Without either of the options the fourth `allocate`
waits forever. `examples/partition` and `examples/pool` check that the owner waits for every lease, so they fail with
`--withdraw-leases`.

## Mixed criticality

Components of different criticality on one device are an important use case: a fault in a less critical
component must not disturb a more critical one. The rule for this design:

> Fault isolation is added at the system level, where it is needed. The canonical ABI, the WIT and
> the compiled components stay the same.

So `detach` doesn't invalidate the references a component still holds, neither pointers nor
[GC views](gcview/README.md). Using them afterwards is an error of this component, and the system decides
whether it has to contain the error. The same component binary can run next to trusted
neighbors with permanent mappings, or behind a protected boundary.

```mermaid
flowchart LR
    subgraph low["less critical"]
        P[producer] --- PL[(pool of this level)]
    end
    subgraph boundary["boundary, configured in the system"]
        F["protected lease, or copy"]
    end
    subgraph high["more critical"]
        V[verify] --> C[use]
    end
    PL --> F --> V
```

### What can go wrong

| Fault of the less critical component | Countermeasure |
| - | - |
| Reads or writes after `detach` | Strict mappings (MMU), an MPU region per attachment, or a copy |
| Changes data after the receiver has checked it | A [protected lease](#protected-leases) before the verification |
| Reaches neighboring blocks in the same page or region | One pool per level, or page aligned partitions |
| Sends malformed data | The receiver verifies it, and handles a failure as an error |
| Keeps an attachment forever | A [limit](#limiting-slow-subscribers) on blocks attached for reading |
| Keeps a lease without attaching it | The host [withdraws it](#limiting-slow-subscribers) when the writer needs a buffer |
| Programs DMA to a wrong address | DMA bypasses the MPU and MMU mappings: the driver belongs to the highest level its DMA can reach, and stops a transfer before publishing the buffer |

Software bounds checks alone aren't sufficient between levels. If all blocks are in one
linear memory (as for [gcview](gcview/HANDOFF.md)) they keep a component inside this
memory, but it holds the blocks of everybody.

### Rules at a boundary

1. **Isolation is a property of the connection**, not of the component. The host or integrator chooses
   permanent, strict or copying for each pair of components. Inside one level permanent
   mappings are fine.
2. **First lease, then verify, then use.** Any other order leaves a gap in which the producer can
   change verified data. The verification runs at the level of the receiver.
3. **Malformed data is an error, not a trap.** A trap of the critical component is a
   disturbance as well, so bounds checks are the second line of defense, not the first.
4. **The critical side never waits for the less critical one.** A less critical subscriber gets a
   [limit](#limiting-slow-subscribers) on the blocks it has attached for reading, and the pool is large enough for the
   sum of all limits. Leases which aren't attached are withdrawn when the publisher needs the buffer. A subscriber which is
   too slow loses messages, the publisher doesn't wait.
5. **Budgets per level.** Pools, storage and handles are limited for each level, so that one
   level can't use up the memory of another.

### Choosing the mechanism

| | Where | Costs |
| - | - | - |
| Strict mapping | Linux, MMU | about 10 µs per attachment, plus page faults |
| Protected lease with permanent read mappings | Linux, MMU | about 8 µs per published buffer plus page faults, readers stay fast |
| MPU region per attachment | e.g. Cortex-M | few regions. On ARMv7-M size and alignment are the same power of two, so the pool has to provide such blocks |
| Copy at the boundary | everywhere | one copy. Often the simplest choice for small data, and no lease crosses the boundary |

### Current state

- **Strict mode of the wasm runtime:** `detach` removes the mapping, so a lease can only be changed through
  shared pages.
- **Permanent mode:** a former writer can still change published data, unless leases are protected
  (`--lease=protect`).
- **A trap ends everything:** writing to a read-only mapping traps. wasmtime then stops the whole store, so all
  components of the composition. Levels which have to survive each other need separate processes.
- **Native build:** no isolation at all.
- **Limit for readers:** `--read-limit=N` is counted for each component, but N is the same for all of them.
- **Missing:** choosing the mode and the limit for each component (`--detach`, `--lease`, `--read-limit` and
  `--withdraw-leases` apply to all), budgets for storage and handles, an `allocate` which doesn't wait, and any use of the MPU.

## Draft: a shared memory canonical option

[PROPOSAL.md](PROPOSAL.md) is a shorter version of this for a discussion of the component model.

The `shared_memory` option of the wit-bindgen fork implements a subset of the
proposal above without any change to the component model. It rewrites the
signatures before generating code:

```wit
summarize: func(readings: list<reading>, threshold: f32) -> list<string>;
// becomes
summarize: func(readings: borrow<memory-block>, threshold: f32,
                result-buffer: borrow<memory-block>) -> returned;

variant returned {
    in-place,             // in the result buffer, detach told the size
    other(memory-block),  // in a different block, typically a lease
    overflow(bytes),      // no result, this size would be sufficient
}
```

- Every parameter containing a `list` or `string` becomes its own
  `borrow<memory-block>`, a lease created by the caller. An offset isn't
  necessary: a bundle is a record, and the pointers inside are relative.
- A result containing one is described by `returned`.
- Everything else is unchanged.

**Results.** The caller lends its buffer exclusively. It owns the buffer all the
time, so it isn't lost on failure, and after `in-place` it creates the lease
itself. This checks that the callee has detached. The callee
chooses between three ways:

```mermaid
flowchart TD
    A[callee has a result] --> B{exists already<br/>in shared memory?}
    B -- yes --> O[other: lease of the existing block,<br/>e.g. from upstream, on to device DMA]
    B -- no --> C{fits into the<br/>buffer of the caller?}
    C -- yes --> I[in-place]
    C -- no --> D{willing to allocate?}
    D -- yes --> N[other: lease of a new, larger block]
    D -- no --> V[overflow: required size]
```

Returning a different block is the normal reaction to an overflow, because the
caller would have to repeat the call (and its side effects) otherwise. The
generated Rust code does this in `Output::fill`, only writing the value is
repeated. `overflow` is for callees which must not allocate or need the
particular buffer. A device driver has to expect a block from elsewhere: it either can
use it for DMA or copies it.

**Lazy access.** The callee gets a handle and decides when and how to access the
data: `attach` maps it, `read` copies it into linear memory. Forwarding it
needs neither. `layout` tells what the
host expects to be faster (see [Strict or permanent mappings](#strict-or-permanent-mappings)). GC languages can only use a copy,
because a mapping can't become a GC object.

**Alignment.** A block starts at a multiple of 8 bytes, which is sufficient for
all canonical ABI types. Only a partition can have a smaller alignment, given
by its start. `layout` reports it. The address modulo 8 is the same for
every attachment, so data aligned for its writer is aligned for every reader.

**Layout.** A block starts with the value, laid out by the `alignment` and
`elem_size` rules of the canonical ABI for 32 bit memories. The only difference:
the pointer of a list or string is an unsigned offset *relative to the position
of the pointer itself*. The data it refers to is always located behind it. This
is `flat-types-rust` with `u32` as the index type. The offset of an empty list or
string has no meaning.

**As a canonical option.** With `canon lift` and `canon lower` options
(`shared-memory`), the core signature would be the one above, but the type of
the component remains `list<reading>`. That is what the rewriting can't provide:

- One side alone could choose shared memory. If the other one uses linear
  memory, the host copies between the block and `realloc`ed memory.
- The host knows the type of the contents, so it can validate them and
  translate handles.

**Checking the contents.** For calls the host knows the type from the signature. The prototype has to be told, see
[below](#checking-the-contents).

**What is missing.**

1. **Types of streams.** The generators turn `stream<list<T>>` into `stream<memory-block>`, so the type is known on both sides, but not
   to the host. As a canonical option `stream<list<T>>` would remain the type of the component, composing different types would fail,
   and the host could check each element without a description.
2. **Exclusive borrow.** The callee can `clone` the borrowed result buffer and
   use it after the call. It can't change published data this way, but it can
   see later contents, or block the owner by keeping it attached. The canonical
   option should forbid this.
3. **Slow subscribers.** The host can [withdraw leases](#limiting-slow-subscribers) which aren't attached. The canonical
   option has to exclude the arguments of a running call from this.
4. **Handles inside of the data.** The index of a resource, stream or future
   only means something to one component. Either the host translates it when
   publishing, or handles are passed separately and the data refers to them by
   position.
5. **Streams inside of named types.** The generators replace each element of a stream or future by a block, also inside of `option`,
   `result` and `tuple` (see [Topics](#topics-streams-of-leases)). A `record` or `variant` containing one would need a second
   version of this type.
6. **Old data for a writer.** Whoever gets a block to write to it can see its previous contents, for example the callee in the
   buffer for the result. This is intentional: with several readers the writer has to consume the objects inside of the
   buffer. Readers can't see old data, see [Old data](#old-data).
7. **Shared pages.** Locks are per byte, but mappings are per page. A component
   writing to a partition can also reach its neighbors in the same page, even if
   they are leased. Between components which don't trust each other partitions
   have to be page aligned. This is a decision of the system design, individual components can't solve it.
8. **Built-ins.** `attach`, `detach`, `read` and `add-storage` refer to a linear
   memory, so they should be canonical built-ins with a `memory` option instead of
   functions of a host interface.

### Checking the contents

A receiver must not rely on relative pointers, discriminants or text from somebody else. The host checks them once, when
the writer detaches the block, and remembers the result:

```mermaid
sequenceDiagram
    participant W as Writer
    participant H as Host
    participant R as Reader
    W->>H: attach(write)
    Note over H: forget results for these bytes
    W->>H: detach-checked(size, type)
    Note over H: unmap, then check
    alt invalid
        H-->>W: error, no valid bytes: nothing to publish
    else valid
        H-->>W: ok
        W->>H: lease
        W->>R: call or publish
        R->>H: is-checked(type)?
        H-->>R: yes: no further checks
    end
```

- **What.** Offsets (bounds and alignment), discriminants, unknown flags, `bool`, `char` and UTF-8. A `list<f32>` only
  needs the bounds of one pointer.
- **Which type.** A `memory-block` has no type, so the writer describes it by a few bytes. The format
  ([`schema.rs`](flat-types-rust/src/schema.rs)) follows the binary format of component model types, without names. The
  reader asks for *its own* type, so a writer can't cheat by naming a different one. With a canonical option the
  host would know the type, and neither function would be visible.
- **How long.** The result belongs to the range of bytes. Leases (and leases of them) refer to the same
  bytes, so forwarding doesn't need another check. Attaching a part of the range for writing removes the result, no matter
  whether by the block, its parent or a partition.
- **Order.** Nobody may write between the check and the lease. So the writable mappings have to be gone *before* the check:
  `--detach=strict` does this anyway, with `--lease=protect` the host removes them at `detach-checked` already. With
  `--detach=keep` alone a faulty writer can still change checked data, as well as published data.
- **Time.** Many lists can refer to the same elements, then visiting all of them takes a time which is quadratic (or worse) in
  the size of the block. So the data must not overlap, which is enforced by a budget: all lists and strings together
  can't be larger than the block. In `make bench` it makes no measurable difference whether the host or the reader checks
  a message. The host saves time once there are several receivers, or a component forwards the data.
- **Without a check.** `is-checked` is false if the writer used `detach`, or if the host doesn't check
  (`--check=off`). Then the generated code of the reader does it, after attaching the lease. The rules are the same for Rust, C++, C
  and the host, tests compare their verdicts on damaged blocks.

[`examples/checked`](examples/checked/src/main.rs) plays a faulty producer (`make run-checked`). Natively the library which
implements the exchange does the same, but everything is part of one process there: this only finds mistakes.

### Old data

A block is used again and again, so it contains older messages, perhaps for somebody else. A reader maps whole pages, and even
inside of a value there are bytes nobody has written: padding, the unused part of a `variant`, or
room between lists. (Compilers also copy padding together with a struct, then it contains leftovers of the stack.) The host clears them while the
writer still has exclusive access:

- **`detach`** clears from the last valid byte to the end of its page, or of the partition. Pages behind are not
  mapped for a lease.
- **`detach-checked`** also clears every byte which doesn't belong to the value, as it visits all parts of the value anyway.

This costs nothing measurable for lists of numbers, and about 10 % for a list of many short strings (`make bench`). There are limits:

- A writer can see the previous contents, and nobody clears what it declares as valid with a plain `detach`.
- With `--detach=keep` a former reader keeps its mapping, so it can see the next message as well.
- Neighbors in the same page remain visible if a partition isn't page aligned.
- The native build doesn't clear anything, because all of the memory is accessible there.

### Topics: streams of leases

A publisher doesn't need its own kind of type in WIT, a function returning `stream<list<sample>>` is sufficient. The generated code
uses three parts:

```mermaid
flowchart LR
    P[producer] -- "allocate, publish" --> B[pub-sub component:<br/>pool of blocks]
    B -- "stream of leases" --> P
    P -- "samples(queue) -> stream" --> S1[subscriber 1]
    P -- "samples(queue) -> stream" --> S2[subscriber 2]
```

- **The type** is only known at the edges, from the WIT. The producer writes a `sample` list and the host checks it. The subscriber
  asks whether the block was checked as the type of *its* WIT, and checks it itself otherwise.
- **The pub-sub component** doesn't know the type, so one implementation is sufficient for all topics. It isn't visible for
  the subscribers: they just get the readable end of a stream.
  A producer in C++ or C imports its interface in the world, then the generator adds a typed `Topic` (C: `T_topic_*`). In Rust this
  is part of the crate `wasm-shm`.
- **Elements** are leases, so the data is written once, no matter how many subscribers there are. The size of the pool limits how many
  messages all subscribers can keep.

**Queues.** Each subscriber has its own queue in the pub-sub component, and chooses its size when it subscribes:

- `publish` adds the message to all queues and returns. A task per queue offers one message after the other to the stream, so
  the messages in the queue are still delivered if the publisher is dropped, and then the stream ends.
- If the queue is full the oldest message is lost, even if it is already offered to the stream: the write is cancelled. So a
  size of 1 means that a slow subscriber gets the latest message, not the one which was next when it stopped reading.
- A queue contains leases, so it doesn't copy anything, but it occupies buffers of the pool. If no buffer is free `allocate` removes the
  oldest message from all queues, until there is one. So a large queue can't block the publisher, but it can displace
  messages in the queues of others. For a guarantee the pool needs enough buffers for all queues.
- Once a subscriber has read a message it owns the lease, and the publisher has to wait for it. This is limited by
  [the host](#limiting-slow-subscribers).

## Ownership transfer in detail

The byte counts passed at `detach` turn a memory block into a channel with
defined ownership, not just a shared scratch area:

1. A producer attaches with `write`. This is exclusive: while it is attached,
   no other attachment succeeds (`busy`).
2. The producer fills the block and calls `detach(valid)`. The block now holds
   `valid` bytes of data, and the producer gives up access.
3. A consumer attaches for reading and sees exactly the valid region.
   - Without `shared`, the data is *moved*: `detach(consumed)` marks bytes as
     taken, and the next reader sees only the rest. A stream of messages can
     be drained piecewise this way.
   - With `shared` set by the producer, the data can be read any number of
     times, by several consumers at once (broadcast, see `clone`).
4. A later write attachment learns how much was left unconsumed, so a
   producer can append to, or recycle, a partially drained block.

Because the host sees every attach and detach, it always knows who may access
the contents. That is what makes copy-based emulation possible, and what
would let a runtime revoke mappings eagerly or lazily without the guests
noticing.

The in-process implementation of the native build (`pub-sub/src/lib.rs`)
follows steps 1 to 3; a write attachment there starts from an empty block
instead of reporting the unconsumed rest. The wasm runtime enforces the
exclusion of step 1 (`busy`) and tracks the valid bytes, but not the consumed ones.

## Rights and partitions

Every handle carries rights, read-write or read-only. The constructor gives
read-write, and `clone` keeps the rights of the handle it is called on. A
read-only handle can't attach for writing (`read-only`).

Partitions let a component that owns a large block act as its allocator, so
the host only provides the mechanism and the policy stays in a guest (compare
the DMA and device driver idea above). `create-partition(start, size, mode)`
returns a block for `[start, start + size)`:

```
block (rw) [0 ........................................ 16384)
  p1 = part(0, 4096, write)      rw   ok
  p2 = part(4096, 4096, read)    ro   ok
  part(2048, 4096, read)              overlap: p1 and p2 are live
  p2.part(0, 100, write)              read-only: p2 can only hand out ro
  p2.part(0, 100, read)          ro   ok, nested partition
  drop(p1)                            [0, 4096) is free again
```

- **Rights only narrow.** A read-write handle can create read-write or
  read-only partitions; a read-only handle only read-only ones.
- **Live siblings don't overlap.** Partitions created from one block, through
  any of its clones, are siblings, and their ranges must be disjoint while they
  are live. A partition is live until its last handle, clones included, is
  dropped. Several readers of one range share it through clones of its
  partition, not through overlapping partitions. Within one partition (and its
  clones) the usual rule applies: write is exclusive, reads are shared.
- **A partition is a block of its own**, with its own size, attach exclusion
  and valid/consumed bytes. Its data is the parent's storage: a write through
  the partition is visible through the parent at offset `start`. It keeps the
  parent's storage alive, even after the parent handle is dropped.
- **The parent's access.** The parent can still attach the whole block, but
  write-exclusive/read-shared holds for each byte of the storage, independent of
  the handle: the parent is `busy` while a partition is attached for writing, and
  vice versa. A partition which isn't attached (or leased) doesn't lock anything.
- **Alignment.** Natively a partition's address is the parent's address plus
  `start`. On an `mmap` host only whole pages can be mapped, so the runtime
  maps from the page boundary at or below `start` and returns the interior
  address. A partition that doesn't start or end on a page boundary therefore
  exposes its neighbors' bytes in those pages. A host that must isolate
  partitions strictly would have to require page-aligned partitions, or copy
  for the unaligned parts.

[`examples/partition`](examples/partition/src/main.rs) checks each of these
rules, on wasm and natively.

## Relation to lazy lowering and caller-provided buffers

[Lazy value lowering](https://github.com/WebAssembly/component-model/issues/383)
and [caller-provided buffers](https://github.com/WebAssembly/component-model/issues/369)
are the component model's planned replacement for `cabi_realloc`. They attack
the allocation half of the cost of passing data:

- With lazy lowering the callee receives a handle to a pending value instead of
  a pointer. It calls `canon value.lower` once it knows where the data should
  go: into an existing buffer, a ring, or nowhere if it turns out to be
  unneeded. The value is still copied, but exactly once and to a destination
  of the receiver's choice.
- With caller-provided buffers the caller decides where results land, which
  avoids allocations in the callee and suits I/O style APIs.

Memory blocks attack the copy itself. The data lives outside every linear
memory, and attaching only changes what is visible where. For large payloads
that travel through several components, the costs differ:

| | copies per hop | allocations per hop | receiver picks destination |
| - | - | - | - |
| today (`realloc`) | 1 | 1 | no |
| lazy lowering | 1 | 0 (receiver may reuse storage) | yes |
| caller-provided buffer | 1 | 0 | caller does |
| memory block handle | 0 | 0 (blocks are pooled) | not needed, data stays put |

The mechanisms compose:

- A memory block attached for writing is a natural *destination* for
  `canon value.lower`. A producer that can't build its data in place pays one
  copy into shared memory, and every later hop is free.
- The "output buffer as last argument" rule in
  [Mapping to WIT](#mapping-to-wit-proposal) is a caller-provided buffer that
  the callee may keep, forward or replace. With lazy lowering's terminology,
  the result is lowered into a buffer supplied by the caller, but ownership of
  that buffer can move with the result.
- Lazy lowering removes the reason to nest lists through `realloc`. A memory
  block plus a [flat representation](https://github.com/WebAssembly/component-model/issues/398)
  removes the reason to *lower* nested lists at all: the consumer reads them
  in place (see `examples/complex`).

So memory blocks wouldn't replace lazy lowering. They would cover the large,
long-lived payloads (frames, tensors, DMA buffers) where even a single copy
per hop dominates the cost.

## Strict or permanent mappings

The locks alone prevent conflicts between well-behaved components. Changing the
mapping at `attach` and `detach` only adds the protection against others. So the host
can choose, and even change its mind for each `detach`:

- **Strict** (`--detach=strict`, default): `detach` removes the mapping. Any later access
  fails to reach the shared data.
- **Permanent** (`--detach=keep`): `detach` only releases the lock. The next `attach` of the
  same bytes finds the mapping in place. If the donated storage is full, the
  oldest unused mapping is replaced, and it is removed when the block is gone.
- `--detach=alternate` switches each time, just for testing.

A client can't tell the difference: all examples give the same output with
each of the three. It would only notice by accessing memory after `detach`, which is an
error in any case. `layout` has a hint (`prefer-attach`), so that clients don't
need to know which of `attach` and `read` is faster in the current mode.

**What permanent mappings give up:** a faulty or malicious component can still read
a block after `detach`, and a former writer can change data it has already
published. All guarantees of a [lease](#leases-publishing-read-only-data) then
depend on the producer. A component which only had read access still can't write.
A sensible policy would be permanent mappings between components which trust
each other, and strict ones or [protected leases](#protected-leases) at trust
boundaries, see [Mixed criticality](#mixed-criticality).

**Measurements** (`make bench`, optimized build, one Linux machine, median of batches,
range of several runs, µs). Accessing one block, including reading all of it once:

| size | `attach`, strict | `attach`, permanent | `read` |
| - | - | - | - |
| 64 B | 12 - 15 | 1.2 | 1.8 - 2.1 |
| 4 KiB | 12 - 14 | 1.3 - 1.5 | 2.0 - 2.6 |
| 64 KiB | 30 - 31 | 5.9 - 6.4 | 12 - 15 |
| 256 KiB | 68 - 76 | 15 - 21 | 57 - 65 |
| 1 MiB | 195 - 243 | 66 - 76 | 229 - 279 |

Permanent mappings reduce `attach` to the cost of two host calls, about 1.2 µs for any
size. Strict ones need about 10 µs for changing the mapping twice, and a page fault
for each page. Strict clients therefore copy up to 64 KiB.

Creating a list, passing it to another component and reading it there, with the
canonical ABI (copy) and the `shared_memory` option of wit-bindgen:

| size | `list<u64>`: copy | strict | permanent | `list<string>`: copy | strict | permanent |
| - | - | - | - | - | - | - |
| 64 B | 0.9 - 1.2 | 20 - 26 | 3.6 - 5.8 | 1.2 - 2.1 | 18 - 25 | 3.6 - 5.8 |
| 4 KiB | 1.5 - 2.6 | 21 - 30 | 4.0 - 6.6 | 17 - 32 | 28 - 40 | 7.3 - 13 |
| 16 KiB | 3.8 - 7.0 | 42 - 48 | 5.2 - 8.6 | 68 - 121 | 53 - 71 | 18 - 36 |
| 64 KiB | 12 - 24 | 118 - 122 | 10 - 16 | 253 - 511 | 155 - 235 | 60 - 107 |
| 256 KiB | 50 - 92 | 238 - 284 | 29 - 45 | 1021 - 1974 | 563 - 860 | 262 - 458 |
| 1 MiB | 310 - 620 | 508 - 941 | 137 - 191 | 4531 - 7700 | 2113 - 2575 | 976 - 1744 |

- For a **single hop with plain data** a strict mapping is slower than the copy at every
  size measured. It can only pay off when the data travels through several components
  without each of them reading it.
- **Permanent mappings** are faster than the copy from 64 KiB on (about 3 times at
  1 MiB), slower for small values.
- For **nested data** permanent mappings are faster from 4 KiB on and strict ones from
  16 KiB on, because
  there is no allocation per string. This is the effect of the flat layout, not
  of the mapping. The canonical numbers include creating the strings in the caller.

## Implementation notes

- **Runtime (wasmtime, Linux).** Each block is an unlinked temporary file of
  the block's size; partitions map the same file at an offset. `add-storage`
  only records the donated regions, per linear memory. They form a pool:
  every attachment takes a free, page-aligned piece of it, so one region of
  `optimum-size(count, size)` bytes serves `count` simultaneous attachments,
  and `attach` returns `no-storage` when nothing fits. `attach` maps the file
  into that piece with `mmap(MAP_FIXED | MAP_SHARED)` (read-only handles map
  `PROT_READ`). `detach` puts a zero-filled anonymous mapping back instead of
  leaving a hole in linear memory, and returns the piece to the pool. The
  runtime finds the guest's memory base by wrapping the lifted resource and
  area types, which uses wasmtime internals.
- **Locks.** Each storage has a table of locked byte ranges, shared by the block and
  everything derived from it. An attachment holds a write or read lock, a lease
  a read lock.
- **Without an MMU.** `minimum-size` and `optimum-size` may return 0. The
  guest then skips `add-storage`, and `attach` returns addresses the guest
  can already reach, e.g. a region the MPU opens for the duration of the
  attachment.
- **Native build.** In the symmetric ABI all components share one address
  space, so blocks are plain heap allocations and `attach` returns their
  address directly; storage sizes are 0.
- **The memory-control proposal.** Core wasm
  [memory-control](https://github.com/WebAssembly/memory-control) would give
  engines a supported way to map into linear memory, replacing the `mmap`
  behind the engine's back. [#568](https://github.com/WebAssembly/component-model/issues/568)
  discusses how the component model could expose such mappings.

## Outlook: ABI v2, lazy lowering and the GC option

Luke Wagner's component model update at the
[Bytecode Alliance Plumbers Summit, October 2026](https://www.youtube.com/watch?v=HBq9DgmCfPk)
places the related work on the roadmap. Timestamps are approximate.

- **ABI v2 is next** ([42:30](https://www.youtube.com/watch?v=HBq9DgmCfPk&t=2550s)).
  It will be an opt-in ABI option, rolled out incrementally and made the only
  option at 1.0. Lazy lowering is its core
  ([43:00](https://www.youtube.com/watch?v=HBq9DgmCfPk&t=2580s)): no more
  `cabi_realloc`, lazy values forwarded to imports without copying through
  the forwarder's memory, the size known before lowering (so a receiver can
  refuse oversized values), recursive values, and ABI options per value.
  Multi-value returns, error context and the stackful async ABI would come
  with it.
- **Caller-supplied return buffers**
  ([45:50](https://www.youtube.com/watch?v=HBq9DgmCfPk&t=2750s)). For
  dynamically sized results that aren't lists, the caller pre-fills the
  return area with a buffer pointer and length. The callee writes the result
  there if it fits, and falls back to a lazy value otherwise.
- **The Wasm GC ABI is on the list for 1.0**, after the next items
  ([47:00](https://www.youtube.com/watch?v=HBq9DgmCfPk&t=2820s)). It's
  motivated by Kotlin, Scala, Dart, Java and OCaml, which currently have to
  copy through linear memory. Weak handles, so that guest GCs can avoid
  ownership cycles, are discussed together with callbacks
  ([49:00](https://www.youtube.com/watch?v=HBq9DgmCfPk&t=2940s)).
- **`stream.forward`** splices a readable end into a writable end so the
  forwarding instance can be torn down early
  ([24:40](https://www.youtube.com/watch?v=HBq9DgmCfPk&t=1480s)).

What this means for memory blocks:

- **ABI v2 is the natural vehicle.** It is being designed now, as an opt-in
  ABI option, with feedback from the new W3C component model subgroup. A
  shared memory option fits the same opt-in, incremental model.
- **Memory blocks can make lazy values zero copy.** A receiver of a lazy
  value already chooses the destination and learns the size first. If the
  bytes behind the value are already in a host memory block (because the
  producer wrote them into an attached block), and the receiver lowers them
  into page-aligned storage, the host can *map* instead of copy, using a
  private copy-on-write mapping. Otherwise it copies. Guests can't tell the
  difference, so the read-only case needs no new WIT type. The explicit
  `exchange` API stays for what lazy values can't express: exclusive write
  access, ownership transfer of a buffer, and device or DMA buffers.
- **Caller-supplied return buffers resemble the "output buffer as last
  argument" rule** in [Mapping to WIT](#mapping-to-wit-proposal). The
  difference: there, ownership of the buffer can move. The callee may keep
  it, forward it, or return a different one (double buffering). That is a
  point worth raising in the ABI v2 discussion.
- **The GC option is a sibling, not a replacement.** It changes where values
  land (GC objects instead of linear memory), not whether they are copied
  between components. GC arrays are accessed through `array.get`/`array.set`,
  so they can't replace mappings into linear memory for C, C++ and Rust code,
  DMA, or targets without a GC. The useful alignment is at the WIT level: one
  buffer type, like the mappable type in
  [#568](https://github.com/WebAssembly/component-model/issues/568), should
  lower sensibly under the linear memory, GC and shared memory options alike.
  GC languages would use memory blocks as resources, wrapped with
  finalizers; weak handles help there too.

## Open questions

- **Drop while attached.** Should dropping the last handle of an attached
  block trap, defer until detach, or unmap immediately?
- **Enforcement cost.** Exclusive write attachment is cheap to check in the
  host. Revoking a mapping when a block is handed on (instead of trusting the
  guest to detach first) costs an MMU operation per hop.
- **Several memories.** With multi-memory a component has more than one linear
  memory. `add-storage` and `attach` would need to name the memory, which the
  canonical ABI's `memory` option could provide.
- **memory64.** `bytes` is `u32`; blocks larger than 4 GiB or 64-bit memories
  need a wider type. The component model spec now has rules for memory64
  (not implemented yet), which `add-storage` and `attach` should follow.
- **Threads.** With shared-everything threads several threads of one
  component could attach the same block. Read attachments generalize; write
  attachments need a per-thread or per-task owner.
- **Side channels.** Mutually distrusting components that read the same
  physical pages share caches. Copy-based emulation is the fallback where
  that matters.
