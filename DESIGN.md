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
- For output objects the caller hands over an empty shared memory buffer as the
  last argument, and the callee returns a buffer with the result. This can be a
  different one, so the callee can prepare a result in advance, see
  [Who owns a block](#who-owns-a-block).
- Arguments are read-only for the receiver, and the storage remains the property
  of the caller, see [Leases](#leases-publishing-read-only-data).

### Argument flattening semantics (still sketchy idea)

- Each parameter should become its own memory block handle, if a bundle is
  intended simply place the parameters in a struct. This is undistinguishable for
  the normal canonical case, with shared memory it makes a difference.

## Who owns a block

There are two kinds of handles, and the WIT tells which one a function uses:

- **`memory-block`: exclusive.** There is exactly one handle, it can't be cloned. So whoever has it can read, write and
  publish the contents, and nobody else can.
- **`lease`: shared and read-only.** Any number of them can exist for the same bytes, and nobody can write meanwhile.

| WIT | In shared memory | Who can see the contents | How long |
| - | - | - | - |
| result `T` | an exclusive block, in exchange for an empty one | only the caller | the caller decides |
| result `borrow<T>` of a method | a lease | the resource, and others | as long as the resource |
| parameter `T` | a lease | the caller, and others | until the call returns, or the callee clones it |
| element of `stream<T>` or `future<T>` | a lease | all subscribers | the receiver decides |

So nobody has to ask whether a result is unique. This is a contract between both sides, visible in WIT.

**Blocks are a pooled resource.** An empty block goes one way, a block with a result the other way, and they don't have to be
the same one. Neither side remembers which block belongs to which call or caller. So the callee can fill the block of one call while
nobody waits for it, and return it with the next one:

```mermaid
sequenceDiagram
    participant C as Caller (has a pool)
    participant F as Callee
    C->>F: call 1, empty block A
    F-->>C: block X, result 1 was prepared before
    Note over F: fills A until the next call
    Note over C: reads X, puts it into its pool
    C->>F: call 2, empty block X (or any other)
    F-->>C: block A with result 2
```

The function `previous-count` in [`examples/typed`](examples/typed/filter/src/lib.rs) does this.

**Borrowed results.** `borrow<T>` lends a value of the resource, for example the latest image of a camera. There is no buffer of the
caller, and no copy. In Rust the compiler makes sure that the value isn't used after the resource:

```wit
resource camera {
    latest: func() -> borrow<image>;
}
```

- WIT only allows `borrow` for handles so far, and not in results. The `wit-parser` of the prototype is extended: `borrow<T>` of a value
  without handles, as (a part of) the result of a method.
- It is useful without shared memory as well: functions which aren't selected return a copy. The caller promises to drop the
  value before the resource, this is all it can notice.
- The prototype doesn't enforce the end of the borrow, see [What is missing](#what-is-missing).

**Publish and subscribe in plain WIT.** With this a message can be a resource, and several messages can lend the same data. Dropping
the last one returns the buffer. [`examples/message`](examples/message/wit/message.wit) needs neither the pub-sub component nor a
special type of stream:

```wit
resource message {
    data: func() -> borrow<list<sample>>;
}
subscribe: func() -> stream<message>;
```

### Handing over a block

The previous owner must not influence the new one, and the new one must not see what it isn't meant to see:

- **Empty block:** `clear` forgets the contents. If there were objects inside, the writer has consumed them before. When a
  *different* component attaches the block for writing, the host sets all bytes to zero.
- **Block with contents:** the same for everything behind the valid bytes.
- **Former owner:** with [protected leases](#protected-leases) the host removes its unused mappings at the same moment.
- **Same component:** nothing is cleared, a writer can see its own previous contents.

The host clears only the bytes the other component could write to. In a pool the callee is the only writer, and the caller only reads and returns
the block. So nothing is cleared, no matter how often the block moves. The costs (`make bench`, µs, permanent mappings):

| size | result with a pool: cleared | trusted | block written by both sides, per round trip: cleared twice | trusted |
| - | - | - | - | - |
| 4 KiB | 3.7 | 3.9 | 1.9 | 1.9 |
| 64 KiB | 8.5 | 8.6 | 3.0 | 1.8 |
| 1 MiB | 87 | 88 | 25 | 1.9 |

The prototype host can't see that a handle moves to another component. It recognizes a new owner by its first `attach` for writing, and remembers
who has written which bytes. A canonical option would know it at the call. `--handover=trust` turns clearing off, for
comparisons. [`examples/handover`](examples/handover/main/src/main.rs) checks both directions (`make run-handover`), and fails with this option.

## Leases: publishing read-only data

Data is passed on as a *lease*: `lease` publishes the valid bytes of a block, as
given to `detach` by the last writer, and returns a handle of a different type.

- **Read-only and unchanging.** A lease can't be attached for writing, and while
  it exists nobody else can write to these bytes either: not through the
  block itself, a partition or the parent (`busy`). If the system allows it, the host can
  [withdraw a lease](#limiting-slow-subscribers) which isn't attached, using it is an error then.
- **The storage stays with its owner.** The receiver owns the handle, not the
  memory. The owner can write again after the last handle derived from the lease
  is dropped. This is the pub-sub model.
- **Publishing needs a detached block.** `lease` fails with `busy` while any part
  of the range is attached for writing, so there is no writable mapping left.
- **Receivers can pass it on**, by `clone` or `create-partition` (a lease of a
  part), each of which keeps the bytes locked.

```mermaid
sequenceDiagram
    participant P as Producer (owns the storage)
    participant H as Host
    participant C as Consumer
    P->>H: attach(write), fill, detach(valid)
    P->>H: lease
    H-->>P: lease
    P->>C: call or publish
    C->>H: attach or read
    P->>H: attach(write)
    H-->>P: busy
    P->>H: released (async)
    C->>H: detach, drop the handle
    H-->>P: released, the storage can be reused
```

For arguments a `borrow` of a lease is passed. The callee can `clone` it to keep the
data. A subscriber owns its lease, because it needs the data longer than the call which
delivered it.

**Waiting.** `released` is an async function which returns once there is neither an
attachment, nor a lease, nor a partition left.

**Pools.** A caller needs a pool of blocks for results: take one which nobody leases any more (`clear` tells this), or create a new one. The
generated code for Rust, C++ and C contains a `Pool`, which learns the needed size from the callee.

The pub-sub component manages memory for others. `allocate` hands out a *partition* of a block in its pool, never the block itself.
Partitions can't overlap, and a lease keeps its partition alive. So
`create-partition` fails with `overlap` until the publisher and all subscribers
dropped their handles, and the pool needs no bookkeeping of its own. If all
blocks are in use `allocate` removes the oldest unread messages from the
[queues](#topics-streams-of-leases), then it waits for `released` of any block. `publish`
sends a lease of the block, and `forward` any other lease.

## Protected leases

Refusing `attach` isn't enough if the producer is faulty: with
[permanent mappings](#strict-or-permanent-mappings) it still has a writable mapping of the data it has
published. So at a protected boundary the host gives a stronger guarantee:

> `lease` leaves no writable mapping of the published bytes, whatever the detach mode is.

This is a decision of the system, not of the components. There is no new function, and correct
components don't notice it. In the runtime it is the option `--lease=protect` (default `trust`):

- `lease`, and a [new owner](#handing-over-a-block), removes the mappings the producer kept for its next `attach`, and makes a mapping read-only if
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
| 64 B | 8.5 (16) | 1.0 (1.5) | 8.4 (9.0) |
| 4 KiB | 8.8 (16) | 1.1 (1.8) | 8.7 (9.3) |
| 64 KiB | 36 (52) | 3.0 (6.0) | 36 (37) |
| 256 KiB | 89 (127) | 8.9 (19) | 89 (94) |
| 1 MiB | 180 (272) | 33 (72) | 180 (209) |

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

- The request is `released`, which only the owner of the block can call. `allocate` does this if no buffer of the pool is
  free, beginning with the one it handed out first. So nothing is withdrawn while there is a free
  buffer, and then only the oldest message which isn't attached.
- An attached block is never withdrawn, nobody loses memory they are using. The same is true for a buffer
  the publisher has allocated but not published yet. If the subscriber detaches its block while the writer
  waits, the writer gets it.
- Everything derived from the lease (clones, partitions) is withdrawn as well. Using it fails with
  `empty`, and `valid` is 0. It never shows the contents of the next message.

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
| Writes to a block it has handed over, or looks for old data in one it gets | The host [removes its mappings and clears the rest](#handing-over-a-block) |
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
| Strict mapping | Linux, MMU | about 5 µs per attachment, plus page faults |
| Protected lease with permanent read mappings | Linux, MMU | about 7 µs per published buffer plus page faults, readers stay fast |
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
summarize: func(readings: borrow<lease>, threshold: f32,
                result-buffer: memory-block) -> result<memory-block, overflow>;

record overflow {
    unused: memory-block,  // an empty block, typically the one of the caller
    required: bytes,       // this size would be sufficient
}
```

- Every parameter containing a `list` or `string` becomes its own
  `borrow<lease>`. An offset isn't necessary: a bundle is a record, and the
  pointers inside are relative.
- A result containing one is a block which belongs to the caller, in exchange for an empty one.
- A `borrow<T>` as the result of a method becomes a `lease`.
- Everything else is unchanged.

**Results.** The caller hands over an empty block, the callee returns a block. There are only two cases:

```mermaid
flowchart TD
    A[callee needs memory for a result] --> B{prepared already?}
    B -- yes --> O[return it, and keep the<br/>block of the caller]
    B -- no --> C{fits into the block<br/>of the caller?}
    C -- yes --> I[write and return it]
    C -- no --> D{willing to allocate?}
    D -- yes --> N[return a larger block,<br/>and keep the other one]
    D -- no --> V[overflow: return an unused block,<br/>and the required size]
```

- **Overflow means that the call didn't happen.** The callee has to decide this before any side effect. So the generated caller
  repeats the call with a larger block, and the user never sees it. The next call starts with the larger size.
- **Functions which take ownership** of a handle, stream or future can't be repeated, as these are gone already. They return just a
  `memory-block`, so the callee has to allocate a larger one. The generators decide this by the signature.
- **Why an overflow returns a block:** otherwise each failure would cost the caller one. It doesn't have to be the same one.
- **Why not in place:** returning the block of the caller isn't a case of its own. It would need a second way to return a result, and it isn't
  faster: a handle is an integer.
- **Data which exists already** and belongs to somebody else can't be a result `T`, as the caller could change it. This is what `borrow<T>`
  is for. A device driver which needs a particular buffer for DMA reports an overflow, or copies.
- **A failed call** (trap) loses the block. The pool creates a new one.

**Lazy access.** The callee gets a handle and decides when and how to access the
data: `attach` maps it, `read` copies it into linear memory. Forwarding it
needs neither. `layout` tells what the
host expects to be faster (see [Strict or permanent mappings](#strict-or-permanent-mappings)). A mapping can't become a GC
object, see [Languages with a garbage collector](#languages-with-a-garbage-collector).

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

### What is missing

1. **Types of streams.** The generators turn `stream<list<T>>` into `stream<lease>`, so the type is known on both sides, but not
   to the host. As a canonical option `stream<list<T>>` would remain the type of the component, composing different types would fail,
   and the host could check each element without a description.
2. **The end of a borrow.** The component model already refuses to drop a resource while it is lent to a call. For `borrow<T>` this has to last until
   the caller drops the result. [#615](https://github.com/WebAssembly/component-model/issues/615) discusses this for handles. The prototype
   doesn't check it: a `clone` of the lease survives the resource, and keeps its memory locked. There is no binary encoding either, the type of
   the component only contains the lease (or the copy).
3. **Slow subscribers.** The host can [withdraw leases](#limiting-slow-subscribers) which aren't attached. The canonical
   option has to exclude the arguments of a running call and borrowed results from this.
4. **Handles inside of the data.** The index of a resource, stream or future
   only means something to one component. Either the host translates it when
   publishing, or handles are passed separately and the data refers to them by
   position.
5. **Streams inside of named types.** The generators replace each element of a stream or future by a block, also inside of `option`,
   `result` and `tuple` (see [Topics](#topics-streams-of-leases)). A `record` or `variant` containing one would need a second
   version of this type.
6. **Seeing a handover.** The prototype recognizes a new owner only when it writes to the block. The canonical option knows both
   components at the call.
7. **Shared pages.** Locks are per byte, but mappings are per page. A component
   writing to a partition can also reach its neighbors in the same page, even if
   they are leased. Between components which don't trust each other partitions
   have to be page aligned. This is a decision of the system design, individual components can't solve it.
8. **Built-ins.** `attach`, `detach`, `read` and `add-storage` refer to a linear
   memory, so they should be canonical built-ins with a `memory` option instead of
   functions of a host interface. Then an address is a value of the core function, with the size
   this memory needs, and it isn't visible in WIT (see [below](#addresses-and-64-bit-memories)).

### Addresses and 64 bit memories

`attach` returns an address, and `add-storage` and `read` get one, but WIT has no type for it. So `address` is a resource which never
exists: its handle is the address itself. It is used only because of the size of a handle:

| | size of an address | size of a handle | |
|---|---|---|---|
| wasm32 | 32 bit | 32 bit | works |
| native code, symmetric ABI | pointer | pointer | works |
| wasm64 | 64 bit | 32 bit | **an address doesn't fit** |

The canonical ABI supports 64 bit memories since 2026: pointers and lengths become `i64`, handles don't. A new type isn't planned,
[because](https://github.com/WebAssembly/component-model/issues/22#issuecomment-3628116702) "there shouldn't be any integer 'pointers' flowing through WIT interfaces". A `u64`
would work, but it is such an integer. Built-ins with a `memory` option solve this without a type: the existing ones which take a pointer already use
`i32` or `i64` depending on the memory.

Until then the generated code refuses to compile for wasm64, as it would cut off addresses without a warning. Everything else fits:

- **The data is the same.** Offsets are relative and `u32` for all components, as in the native build, which has 64 bit pointers. So components with 32 and 64 bit
  memories can share a block. In linear memory a list takes 8 or 16 bytes, so there they always need a copy.
- **`bytes` is large enough.** The canonical ABI limits each list to less than 256 MiB, for 64 bit memories as well.
- **[gcview](gcview/README.md)** accepts guests with a 64 bit memory (tested), the blocks are in a memory of their own.

Nothing of this is tested with a 64 bit component: wasm-tools can create them, but Wasmtime can't run them yet (January 2027).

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

- A writer can see its own previous contents, but [not those of others](#handing-over-a-block). With several readers it has to consume the
  objects inside of the buffer before it writes to it again, so this is intentional.
- Nobody clears what a writer declares as valid with a plain `detach`.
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
     times. A [lease](#leases-publishing-read-only-data) makes this available
     to several consumers at once (broadcast).
4. A later write attachment learns how much was left unconsumed, so a
   producer can append to, or recycle, a partially drained block.

The block itself moves to the consumer for this, see [Who owns a block](#who-owns-a-block).
Because the host sees every attach and detach, it always knows who may access
the contents. That is what makes copy-based emulation possible, and what
would let a runtime revoke mappings eagerly or lazily without the guests
noticing.

The in-process implementation of the native build (`pub-sub/src/lib.rs`)
follows steps 1 to 3; a write attachment there starts from an empty block
instead of reporting the unconsumed rest. The wasm runtime enforces the
exclusion of step 1 (`busy`) and tracks the valid bytes, but not the consumed ones.

## Partitions

Partitions let a component that owns a large block act as its allocator, so
the host only provides the mechanism and the policy stays in a guest (compare
the DMA and device driver idea above). `create-partition(start, size)`
returns a block for `[start, start + size)`, as exclusive as any other one:

```mermaid
flowchart TD
    B["block, 16 KiB<br/>busy while it has partitions"]
    B --> P1["p1 = part(0, 4096)"]
    B --> P2["p2 = part(4096, 4096)<br/>busy as well"]
    B -. "part(2048, 4096)" .-> X["error overlap:<br/>p1 and p2 are live"]
    P2 --> N["nested = p2.part(0, 100)"]
    P1 --> L1[lease] --> L2["clone, or lease of a part"]
```

- **A partition takes the memory away from its parent.** The parent can't be attached, leased, read or cleared (`busy`) while it
  has one, only create more of them in the remaining range. So each byte has one owner.
- **Live partitions don't overlap.** One is live until its handle and everything derived from it (leases and nested partitions) is
  dropped, then the range is free again. Several readers of one range share it through leases, and these can overlap.
- **A partition is a block of its own**, with its own size and valid bytes. Its data is the parent's storage: what was written to
  the partition is visible through the parent at offset `start` afterwards. It keeps the
  parent's storage alive, even after the parent handle is dropped.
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
  the callee may keep or replace. With lazy lowering's terminology,
  the result is lowered into a buffer supplied by *a* caller, and the ownership of
  the buffer moves with the result.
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
| 64 B | 6.1 - 6.7 | 0.5 | 0.9 |
| 4 KiB | 6.4 - 6.5 | 0.6 | 1.1 |
| 64 KiB | 14 | 2.5 | 5.1 - 5.4 |
| 256 KiB | 34 | 8.3 | 21 - 39 |
| 1 MiB | 83 | 32 | 99 - 104 |

Permanent mappings reduce `attach` to the cost of two host calls, about 0.5 µs for any
size. Strict ones need about 5 µs for changing the mapping twice, and a page fault
for each page. Strict clients therefore copy up to 64 KiB.

Creating a list, passing it to another component and reading it there, with the
canonical ABI (copy) and the `shared_memory` option of wit-bindgen:

| size | `list<u64>`: copy | strict | permanent | `list<string>`: copy | strict | permanent |
| - | - | - | - | - | - | - |
| 64 B | 0.1 | 12 | 3.2 | 0.4 | 12 | 3.3 |
| 4 KiB | 0.7 | 14 | 3.5 | 11 - 12 | 19 | 8.4 - 8.7 |
| 16 KiB | 2.1 | 21 | 4.5 | 43 - 46 | 40 | 24 |
| 64 KiB | 7.9 | 53 | 8.2 | 169 - 181 | 131 - 133 | 85 - 89 |
| 256 KiB | 31 | 124 | 23 | 690 - 716 | 425 - 428 | 331 - 336 |
| 1 MiB | 124 - 129 | 284 - 289 | 87 | 2749 - 2886 | 1510 - 1522 | 1318 - 1341 |

The other direction, a function returning a `list<u64>` which the caller reads. The `borrow` is a method lending an existing list:

| size | copy | strict | permanent | `borrow`, strict | `borrow`, permanent |
| - | - | - | - | - | - |
| 64 B | 0.2 | 12 | 3.5 | 2.7 | 2.1 |
| 4 KiB | 0.7 | 14 | 3.8 | 3.0 | 2.3 |
| 16 KiB | 2.3 | 21 | 4.8 | 4.0 | 2.7 |
| 64 KiB | 8.4 | 54 | 8.5 | 16 | 4.2 |
| 256 KiB | 33 - 70 | 125 | 24 | 35 - 36 | 10 |
| 1 MiB | 196 - 282 | 228 - 232 | 88 | 75 - 76 | 34 |

- For a **single hop with plain data** a strict mapping is slower than the copy at every
  size measured, except for large results (about the same at 1 MiB). It can only pay off when the data travels through several components
  without each of them reading it.
- **Permanent mappings** cost the same as the copy at 64 KiB, and less for larger data (1.4 times as fast at
  1 MiB for an argument, 2 to 3 times for a result). They are slower for small values.
- **Borrowed results** don't create a new value, so the time is the one for reading it, plus 2 to 3 µs for the call and the lease.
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
  into that piece with `mmap(MAP_FIXED | MAP_SHARED)` (`PROT_READ` unless
  it is for writing). `detach` puts a zero-filled anonymous mapping back instead of
  leaving a hole in linear memory, and returns the piece to the pool. The
  runtime finds the guest's memory base by wrapping the lifted resource and
  area types, which uses wasmtime internals.
- **Locks.** Each storage has a table of locked byte ranges, shared by the block and
  everything derived from it. An attachment holds a write or read lock, a lease
  a read lock. Another table has the ranges which perhaps aren't zero, and the
  linear memory of their last writer. This is how the host recognizes a [new owner](#handing-over-a-block).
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
  point worth raising in the ABI v2 discussion. Another one is returning a lazy
  value of a resource, `borrow<T>` tells how long it has to stay available.
- **The GC option is a sibling, not a replacement.** It changes where values
  land: in GC objects instead of linear memory. Between two components with this option immutable objects are
  passed on without a copy, but GC arrays are accessed through `array.get`/`array.set`,
  so they can't replace mappings into linear memory for C, C++ and Rust code,
  DMA, or targets without a GC. The next section describes how both fit together.

## Languages with a garbage collector

Compared with the `gc` option of the canonical ABI, [#773](https://github.com/WebAssembly/component-model/pull/773) at `e2eac9d`. It
is still a draft, and wasm-tools has removed its support for an older version in December 2026. So this is a design, apart from
[gcview](gcview/README.md).

**The WIT stays the same.** Both options implement the same value semantics, and share by not changing anything:

| | `gc` option | shared memory |
| - | - | - |
| shared data | immutable objects | a lease |
| kept alive by | the collector | the last handle of the lease |
| result `T` | nobody can change it, so the callee can keep it as well | belongs to the caller, which can change it |
| result `borrow<T>` | the same as `T` | a lease, limited by the resource |
| validation | once, when it is lifted. Passing the object on needs no further check | once, the host remembers it for the lease |
| not shared | types with handles, streams, futures or error contexts | the same types are excluded from `borrow<T>` |

An interface designed with just GC languages in mind would use `T` everywhere, because it costs nothing there. `borrow<T>` tells the
others that no copy is needed.

**Different options on both sides** need an adapter, which is a part of the host:

| caller | callee | arguments | result `T` | result `borrow<T>` |
| - | - | - | - | - |
| GC | shared memory | written to a block, lent for the call | the adapter supplies the empty block and repeats the call after an overflow. It creates GC objects and keeps the block for the next call | GC objects, then the lease is dropped |
| shared memory | GC | GC objects | written to the block of the caller, or to a larger one of the adapter | written to a block of the adapter, and leased |

- **A GC callee never reports an overflow.** An overflow means that the call didn't happen, but the size is only known after
  the callee has returned. This is why it is important that a callee can return any block.
- **The adapter drops a lease as soon as the objects exist.** The collector has no fixed time to do so. A lease owned by a GC object would lock
  the buffer of the writer until a finalizer runs, and [#752](https://github.com/WebAssembly/component-model/issues/752) shows that
  finalizers aren't settled. A component which wants to forward a lease has its handle as a resource, and drops it explicitly.
- **One copy, not two.** `read` and `attach` need a linear memory, so a guest would have to copy from there into its objects. The host knows
  the type, and can create them from the block directly. This isn't implemented.
- **Strings** are UTF-8 in a block. Languages with UTF-16 need a conversion, as with linear memory.

**Views avoid the copy** for guests which only read. [gcview](gcview/README.md) compiles the GC instructions of a module into loads from the block.
The guest uses exactly the types of the `gc` option, so it doesn't know the difference.

- **The lifetime follows from the types.** The pass rejects views in globals, tables or other objects. They only live in
  parameters, locals and results. So the adapter holds the lease until the call has returned, and the use of a returned view is over.
  The guest never calls `detach`.
- **Protection doesn't need an MMU,** if the host itself runs the pass: a guest can't construct a reference, each access to an element is checked,
  and the block was verified as this type and can't change. So permanent mappings would be sufficient. This is
  [tested with hostile modules](gcview/README.md#trust). These tests found a way around it: `call_indirect` accepted an integer as a reference, as both are an `i32`
  after the pass. Functions with views can only be called directly now. The host still has to compare the types of imports and exports before the pass.
- **It isn't for usual GC languages.** A module with mutable objects of its own is rejected, as the compiled code couldn't tell
  both kinds of references apart. These need support by the engine (arrays with external contents), or the copy.

**Lists with a fixed length** have the same GC type as other lists. This is correct: a GC array knows its length, wasm has no array type
with a static one, and lifting a `list<T, N>` traps if the length isn't N. A view has no object which could know the length, it
consists of an address and a length. This has two consequences:

- **Loading a list from a field or element** requires to know what is stored there: the elements, or their position and length. The pass takes this
  from the WIT type of the blocks, which is the `schema` of `detach-checked`. It rejects a module if the same record or list type would
  need both, for example with `list<list<f32>>` and `list<list<f32, 3>>`. Declaring separate types isn't a solution: they are equal for wasm, so an
  optimizer can merge them.
- **The adapter has to check the length** if a guest returns a view as `list<T, N>`, because its type only says that it is a list. For an argument the
  adapter supplies N itself.

Inside of a record such a list is a separate object, but so is a nested record or tuple. The difference is in arguments and results: a tuple is
passed as N values, and with linear memory a `list<T, N>` as well, but with the `gc` option it is an array. Passing three `f32` to another instance
takes 6.8 ns this way and 2.1 ns as values (V8 of Node 24, including the creation of the array).

## Open questions

- **Drop while attached.** Should dropping the handle of an attached
  block trap, defer until detach, or unmap immediately?
- **Enforcement cost.** Exclusive write attachment is cheap to check in the
  host. Revoking a mapping when a block is handed on (instead of trusting the
  guest to detach first) costs an MMU operation per hop.
- **Several memories.** With multi-memory a component has more than one linear
  memory. `add-storage` and `attach` would need to name the memory, which the
  canonical ABI's `memory` option could provide.
- **memory64.** `address` doesn't work with 64 bit memories, this needs built-ins. The data and its
  sizes fit, see [Addresses and 64 bit memories](#addresses-and-64-bit-memories).
- **Threads.** With shared-everything threads several threads of one
  component could attach the same block. Read attachments generalize; write
  attachments need a per-thread or per-task owner.
- **Side channels.** Mutually distrusting components that read the same
  physical pages share caches. Copy-based emulation is the fallback where
  that matters.
