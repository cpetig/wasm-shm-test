# Zero-copy shared memory for Wasm components

The [component model](https://component-model.bytecodealliance.org/) is
*shared-nothing*: every component owns its linear memory, and every `list` or
`string` that crosses a component boundary is copied into the receiver's memory.
For small values that is cheap. For camera frames, audio buffers, tensors or
network packets passed along a pipeline of components, each hop costs a copy
and an allocation.

This repository is a working proof of concept for a different approach.
**Shared memory blocks** are resources owned by the host. Components pass
*handles* to them across boundaries instead of bytes. A component that wants to
read or write the contents *attaches* the block, and the host maps it into the
component's linear memory. The component works on it with ordinary loads and
stores, then *detaches* it again.

The sandbox stays intact:

- a block is only visible while it is attached
- a block has one owner, which can move to another component. Sharing the contents needs a *lease*, and nobody can write while there is one
- the guest never chooses the address: it donates a region of its own memory
  and the host decides where inside it to map the block

A host without an MMU or `mmap` can emulate the same API by copying at attach
and detach time. Guests behave the same either way.

Only the host can implement this, because it needs access to each guest's
linear memory. The interface is still written in WIT
([`wit/shm.wit`](wit/shm.wit)), so existing tooling and bindings generators
work unchanged.

For the reasoning behind the design, and how it could become part of the
canonical ABI, see [DESIGN.md](DESIGN.md).

## How it works

The minimal example passes one block to another component three times, and
each time the other component increments a byte in it:

```mermaid
sequenceDiagram
    participant M as main (component)
    participant H as host (runtime)
    participant I as impl (component)
    M->>H: optimum-size, then add-storage(region in M's memory)
    M->>H: memory-block(1024) → handle
    M->>I: image.increment(borrow handle, 512)
    I->>H: add-storage(region in I's memory), once
    I->>H: attach(handle, write) → address in I's memory
    Note over I: memory[512] += 1, ordinary store
    I->>H: detach(handle)
    I-->>M: return
    M->>H: attach(handle, read) → address in M's memory
    Note over M: reads 3 after three calls, no bytes copied between components
    M->>H: detach(handle)
```

The interface in short (`test:shm/exchange`, see the comments in
[`wit/shm.wit`](wit/shm.wit) for the full semantics):

| function | purpose |
| -------- | ------- |
| `constructor(size)` | create a block, owned by the host |
| `minimum-size()` | how much storage attaching this block needs (adds page alignment padding) |
| `optimum-size(count, size)` | storage for `count` simultaneous attachments, independent of a block |
| `add-storage(area)` | donate a region of the caller's linear memory for future attachments |
| `attach(options)` | map the block into that region: `write` is exclusive, otherwise shared read (`busy` on conflict) |
| `detach(consumed)` | unmap; the byte count transfers ownership of the contents (see DESIGN.md) |
| `detach-checked(consumed, schema)` | the same after writing, and the host checks that the contents are a valid value of this type |
| `is-checked(schema)` | did the host check these contents as this type? Otherwise the reader has to |
| `create-partition(start, size)` | hand out a sub-range as a block of its own (see below) |
| `lease()` | publish the valid bytes: a handle of the type `lease`, nobody can write to them until it is dropped (see below) |
| `clear()` | forget the contents, for example before handing over an empty block |
| `released()` | async, wait until there is no attachment, lease or partition of this block |
| `read(area)` | copy the valid bytes instead of attaching the block, often faster for small ones |
| `layout()` | size, valid bytes, alignment (8, only partitions can have less), and whether to prefer `attach` over `read` |

A `lease` has `attach`, `detach`, `read`, `create-partition`, `is-checked` and `layout` as well, but only for reading, and `clone` for a
further reader. A `memory-block` can't be cloned: there is one handle, and whoever has it is the only one with access.

**Partitions** let a management component own a large block and hand out
pieces of it, like an allocator. `create-partition` returns a new block for
`[start, start + size)`:

- the parent can't be used while it has partitions (`busy`), only its remaining range can be partitioned. So each byte has one owner
- live partitions of the same block must not overlap (`overlap`); a range is
  free again once its partition and all leases of it are dropped
- a partition is a block of its own (size, attach exclusion, valid bytes),
  keeps the parent's storage alive, and can be partitioned again

**Leases** publish data. The receiver of a lease can rely on unchanging
contents. The storage remains with its owner, who can write again after the last
lease (clones and partitions included) is dropped. See
[DESIGN.md](DESIGN.md#leases-publishing-read-only-data).

**Handing over** a block gives the memory to another component, with its contents or empty. The new owner never sees more than the valid
bytes, and the former one can't change them any more. See [DESIGN.md](DESIGN.md#handing-over-a-block).

On Linux, the bundled runtime backs every block with an unlinked temporary
file. `attach` calls `mmap(MAP_FIXED | MAP_SHARED)` on that file into a free,
page-aligned piece of the donated storage, which is why storage needs up to
two extra pages per attachment (`minimum-size`, `optimum-size`). Two
components attached to the same block share the same physical pages.

## What's in this repository

The examples build on each other:

| | example | shows |
| - | ------- | ----- |
| 1 | [`examples/minimal`](examples/minimal) | the bare primitives: one block, two components, the sequence above |
| 2 | [`pub-sub`](pub-sub) | a publisher/subscriber component built *on top of* the primitives: leases travel over `stream<lease>` to several subscribers (zero copy fan-out) |
| 3 | [`examples/complex`](examples/complex) | structured data: a `list<string>` built mostly in place with [flat data types](https://github.com/cpetig/flat-types-rust), read by two subscribers without any copy after construction |
| 4 | [`examples/partition`](examples/partition/src/main.rs) | the rules for partitions and leases, one checked step at a time (overlap, `busy`, nesting, lifetime) |
| 4a | [`examples/checked`](examples/checked/src/main.rs) | a faulty producer can't publish invalid data, the host checks it (`make run-checked`) |
| 4b | [`examples/boundary`](examples/boundary/src/main.rs) | a faulty producer can't change data it has published, if the host protects leases (`make run-boundary`) |
| 4c | [`examples/handover`](examples/handover/main/src/main.rs) | a block moves to another component, which doesn't see previous contents (`make run-handover`) |
| 5 | [`examples/typed`](examples/typed) | ordinary WIT with lists, strings and records, passed in shared memory by [generated code](#generating-code-the-shared_memory-option) in Rust, C++ and C |
| 5b | [`examples/topic`](examples/topic) | publish and subscribe [with types defined in WIT](#publish-and-subscribe-streamt): producers and subscribers in Rust, C++ and C (`make run-topic`) |
| 5c | [`examples/message`](examples/message/wit/message.wit) | the same with a resource lending its contents (`borrow<T>`), without the pub-sub component (`make run-message`) |
| 6 | [`examples/pool`](examples/pool/src/main.rs) | a publisher recycling its buffers: leases, waiting for subscribers, forwarding existing data, queues for slow subscribers |
| 6b | [`examples/limit`](examples/limit/src/main.rs) | a slow subscriber can't use up the pool, if the host limits its attachments and withdraws unused leases (`make run-limit`) |
| 7 | [`examples/bench`](examples/bench) | attaching, reading, results and the copying ABI compared (`make bench`) |

Example 2 makes the point that the host only provides the mechanism. The
policy (pooling buffers, fanning out to subscribers) lives in an ordinary,
composable guest component.

Supporting pieces:

| directory | contents |
| --------- | -------- |
| [`wit/`](wit) | `shm.wit`: the `exchange` and `pub-sub` interfaces and the worlds of the examples |
| [`runtime/`](runtime) | wasmtime-based host: implements `exchange` with `mmap` and runs a composed component |
| [`pub-sub/rust-client/`](pub-sub/rust-client) | crate `wasm-shm`: Rust bindings for using `exchange` and `pub-sub` |
| [`pub-sub/wasi-clocks/`](pub-sub/wasi-clocks) | Rust bindings for importing `wasi:clocks` 0.3 |
| `wit-bindgen/` | submodule: fork of wit-bindgen (WASI 0.3 support, plus the native build option) |
| `flat-types-rust/` | submodule: the flat data types used by example 3 |
| [`gcview/`](gcview) | experiment: reading blocks with Wasm GC instructions and the types of the proposed GC ABI, lowered to plain loads (needs only Node) |

## Generating code: the `shared_memory` option

The wit-bindgen fork can do the attaching, writing and reading of flat data
for you, in Rust, C++ and C. The WIT doesn't mention shared memory:

```wit
summarize: func(readings: list<reading>, threshold: f32) -> result<list<string>, string>;
```

```rust
wit_bindgen::generate!({
    path: "../wit",
    world: "app",
    // "all", an interface, or a single function ("test:typed/analysis#summarize")
    shared_memory: ["test:typed/analysis"],
});

let readings: Block<List<Reading>> = Buffer::new(4096).fill(|mut w| { /* write in place */ })?;
// empty buffers for results, each call hands over one of them
let pool = Pool::new(1024);
let summary = summarize(&readings, 5.0, &pool)?;
summary.read(|view| /* read in place */)?;
// its memory goes to the pool, for the next result
drop(summary);
let next = summarize(&readings, 25.0, &pool)?;
```

The callee gets an `Input` for each such parameter and an `Output` for the result:

```rust
fn summarize(readings: Input<'_, List<Reading>>, threshold: f32, result: Output<Summary>)
    -> Result<Reply<Summary>, CallError>
{
    let readings = readings.view(); // attaches or copies, nothing happens before
    result.fill(|w| { /* write in place */ })
}
```

The result is an `Owned<Summary>`: nobody else has access to this memory. `summary.lease()` shares it, for example as the argument
of another function. The pool doesn't use the memory again before all leases are gone.

- `result.fill` writes to the buffer of the caller. If this is too small it
  calls the closure again with a larger one, which the caller gets instead.
- `Ok(value.into())` returns any other `Owned` value without copying it. `result.into_buffer()` keeps the buffer of the caller, for example to
  prepare the result of the next call in it.
- `Ok(result.overflow(size))` asks for a larger buffer. This is only allowed before any side effect, because the generated caller then repeats the
  call with a larger one. Functions which take ownership of a handle, stream or future can't be repeated. They return the `Owned`
  value directly, and always have to provide one.
- `readings.to_block()` keeps an argument after the call, or passes it on. The
  buffer of the caller is `busy` as long as this block exists, `buffer.released().await` waits until this is over.

The generated code
attaches or copies the data, whatever the host expects to be faster
([measurements](DESIGN.md#strict-or-permanent-mappings)). The linear memory only grows
until there is room for all simultaneous attachments, or not at all if you donate
enough with `add-storage` before.

### Lending a value: `borrow<T>`

A method can return `borrow<T>`, this is an extension of WIT. It lends a value of the resource instead of creating a new one:

```wit
resource accumulator {
    latest: func() -> borrow<list<f32>>;
}
```

The implementation returns a `Block` (a lease). The caller doesn't need a buffer, and gets a `Borrowed<'_, T>` which can't outlive the
resource. In C++ and C you have to take care of this yourself: drop it before the resource. Functions which don't use shared memory return
a copy. This is possible for values without handles, also inside of an `option`, `result` or `tuple`.

### C++ and C

```sh
wit-bindgen cpp wit --world app --shared-memory test:typed/analysis
wit-bindgen c wit --world app --shared-memory test:typed/analysis
```

Signatures and layout are the same for all languages, so they can call each other. Lists, strings and
records are structs which you access directly. In C++ the types are named as in Rust:

```cpp
Buffer arguments(4096);
auto readings = arguments.Fill<List<Reading>>([](wit::flat::Writer &w, auto &list) {
  Reading *r = w.Allocate(list, 1);
  if (r == nullptr)
    return false; // too small
  r->id = 1;
  w.Set(r->name, "low"); // the writer remembers errors
  return true;
});
Pool pool(1024);
auto summary = Summarize(*readings, 5.0f, pool); // std::expected<Owned<...>, CallError>
auto access = summary->Read();                   // attaches or copies, and checks the contents
for (const wit::flat::String &line : (*access)->value()) { /* line.view() */ }
```

In C each type gets functions with its name as the prefix, the generated header explains them. A call with a result is a loop, because the callee
can ask for a larger buffer:

```c
app_shm_pool_t pool = { .size = 1024 };
do {
  test_typed_analysis_summarize(readings, 5, app_shm_pool_take(&pool), &returned);
} while (T_receive(&pool, &returned, &summary, &status));
// T_read_owned to access it, T_lease to share it, and then
T_recycle(summary, &pool);
```

The callee uses `T_fill` and `T_return`. See [`examples/typed/cpp`](examples/typed/cpp) and
[`examples/typed/c`](examples/typed/c), which do the same as the Rust example.

- An `enum` and `flags` look as usual, a tuple has `Get<0>()` or structured bindings (`auto &[a, b]`) in C++ and the
  fields `f0`, `f1` in C. A `variant` has `get_<case>()` and `emplace_<case>()` in C++, and `tag` and `val` in C.
- C++ needs `std::expected` (C++23, or a replacement for C++20), and references passed to an async
  function have to stay valid until it is done.
- With `--async-api future` C++ can't repeat a call: an asynchronous function returns an error if the buffer was too small, and the next call
  uses a larger one. The default (coroutines) doesn't have this restriction.
- Also works natively (`--symmetric`), see [below](#native-build-option-symmetric-abi).
- Not implemented: `--split-interfaces` for C++, and `--no-helpers` for C.

### Publish and subscribe: `stream<T>`

A topic is a function returning a stream, so both sides know its type from the WIT:

```wit
interface sensor {
    /// each call subscribes to the same data, `queue` is the number of unread elements to keep
    samples: func(queue: u32) -> stream<list<sample>>;
}
```

The generated code turns this into a stream of blocks. All subscribers get a lease of the same block, nothing is copied. In
Rust the producer needs a `Topic`, which contains the pool of buffers:

```rust
let topic = Topic::<List<Sample>>::new(4, 1024); // buffers, size
// implementation of `samples`
fn samples(queue: u32) -> Stream<List<Sample>> { topic().subscribe(queue) }
// waits for a free buffer, writes in place and sends it to all subscribers
topic.publish(|mut w| { /* ... */ w.finish() }).await?;
```

```rust
let mut stream = samples(1); // only the latest
while let Some(block) = stream.next().await {
    block.read(|samples| /* read in place */)?;
} // dropping the block gives the buffer back to the producer
```

- C++ has the same `Stream<T>` and `Topic<T>`, with `co_await stream.Next()`, `topic.Subscribe(queue)` and
  `co_await topic.Publish(f)`. As usual `f` is a `bool(wit::flat::Writer &, T &)`.
- In C read from the stream of leases as usual, and convert each with `T_from_lease`. The producer uses `T_topic_new`,
  `T_topic_subscribe`, `T_topic_allocate`, `T_topic_send` and `T_topic_drop`: allocate a buffer, write to it as for an argument
  (`T_create`), then `T_complete` and send it.
- The world of a producer in C++ or C needs `import test:shm/pub-sub;`, otherwise nothing of this is generated. In Rust the crate
  `wasm-shm` contains this import. See the [producers in all three languages](examples/topic).
- A stream can be an argument as well. `topic.forward(block)` publishes data of somebody else without copying it.
- Each subscription has a queue for unread elements. If it is full the oldest one is lost for each new one, so with a size of 1 a slow
  subscriber always gets the latest. The publisher never waits for somebody to read
  ([details](DESIGN.md#topics-streams-of-leases)). The size doesn't have to be an argument, the producer can choose it as well.
- `Topic` uses the [`pub-sub`](pub-sub) component, so this has to be part of the composition.
- The component model only sees `stream<lease>`. So composing doesn't notice if the types differ, but reading does:
  the contents are checked against the type of the reader.
- Without the pub-sub component: a stream of resources, each of them [lending](#lending-a-value-borrowt) its contents. This is usual WIT except for
  the `borrow<T>`, and the publisher decides itself what happens with slow subscribers. See [`examples/message`](examples/message/source/src/lib.rs).
- State shared by several calls of a component needs a `static`: with `wasm32-wasip3` each task has its own `thread_local!` in
  Rust. In C and C++ (wasi-sdk 35) all tasks share the `_Thread_local` variables instead, so state of a single task belongs to
  `<world>_context_set_0` in C, or into the coroutine in C++.

### Rules for all languages

- The contents of each block are checked once: offsets, alignment, discriminants, unknown flags, `bool`, `char` and UTF-8.
  The host does this when the writer detaches it ([details](DESIGN.md#checking-the-contents)), otherwise the reader. Invalid
  data is an error, afterwards the access can't fail.
- Parameters and results without a list or string are passed as usual.
- An async function can use the memory of its arguments until it returns, also while it waits. Cancelling the call
  releases them.
- The WIT dependencies need the package `test:shm`. The runtime part of the generated code is the
  crate `wasm-shm` for Rust, the generated file `wit_shm.h` for C++, and included for C.
- The option changes the type of the component, so **both sides have to
  select the same functions**. Composing fails otherwise.
- Functions directly inside of a world are selected by `$root` (all) or `$root#name`, for example
  `--shared-memory 'test:typed/analysis,$root'`. In Rust `generate!` then defines `MemoryBlock`, `Lease` and `Returned` next to
  your code, so don't import them from `wasm_shm` as well.
- A `map<K, V>` has the same layout and type as `list<tuple<K, V>>`. The order is the one of the writer, and
  nobody checks for duplicate keys.
- A list with a fixed length is stored in place, without an offset: `[T; N]` in Rust, `wit::flat::Array<T, N>` in C++, and
  a struct with the array `items` in C.
- A `future<T>` works like a `stream<T>` with a single block: `future.get().await` in Rust, `co_await future.Get()` in C++. To send
  one create a future of a `Lease` and write `block.into_lease()` (`T_into_lease` in C).
- Streams and futures can be a part of `option`, `result` and `tuple`, for example
  `tuple<stream<string>, option<future<string>>>`. These types are passed as usual, and only the elements are blocks. So the
  other parts can't contain a list or string: `tuple<stream<string>, string>` is an error, use two parameters instead.
- Not implemented, reported as an error: streams and futures inside of a `record`, `variant` or list, or of another stream or
  future, records with more than 32 fields, and tuples with more than 16 elements. Handles, streams and futures inside of
  shared data need support by the host. `borrow<T>` can't be a part of a list, `record` or `variant`.

DESIGN.md has the [details and the open points](DESIGN.md#draft-a-shared-memory-canonical-option)
of turning this into a canonical option.

## Related work

This prototype explores one point in a larger design space. Proposals in the
component model that address the same copying cost:

| proposal | idea | relation to this repository |
| -------- | ---- | --------------------------- |
| [Lazy value lowering (#383)](https://github.com/WebAssembly/component-model/issues/383) | instead of `cabi_realloc`, the receiver gets a handle to a pending value and copies it with `canon value.lower` to wherever it wants | removes the allocation and lets the receiver choose the destination, but still copies once per hop; shared memory blocks remove the copy too |
| [Caller-provided buffers (#369)](https://github.com/WebAssembly/component-model/issues/369) | the caller supplies the storage for a result (`readable-buffer`/`writable-buffer` built-ins) | the same "caller owns the storage" idea that `add-storage` uses; an empty memory block passed as an argument is a caller-provided buffer that the callee can also keep, and return a different one |
| [Borrows in results (#615)](https://github.com/WebAssembly/component-model/issues/615) | a function can return a borrowed handle | `borrow<T>` for values needs the same rule for the end of the borrow |
| [Flat data representation (#398)](https://github.com/WebAssembly/component-model/issues/398) | relative-pointer, position-independent encodings of lists and strings | makes structured data meaningful at any mapping address; example 3 is the prototype |
| [Memory mapping in the CM (#568)](https://github.com/WebAssembly/component-model/issues/568) | expose core wasm `memory.map` as a mappable WIT type | the discussion links this repo's [DESIGN.md](DESIGN.md); `attach`/`detach` would become built-ins on top of it |
| [memory-control](https://github.com/WebAssembly/memory-control) | core wasm proposal for mapping and protecting regions of linear memory | what a non-hack runtime implementation would use instead of `mmap` behind the engine's back |
| [Wasm GC ABI (#525)](https://github.com/WebAssembly/component-model/issues/525) | an ABI option that passes values as GC objects instead of through linear memory | a sibling option: both share immutable data, and use the same WIT. [DESIGN.md](DESIGN.md#languages-with-a-garbage-collector) describes how they fit together |
| [Symmetric ABI (#386)](https://github.com/WebAssembly/component-model/issues/386) | a calling convention to link components natively | the optional native build of this repository (see below) |

According to the component model
[Explainer](https://github.com/WebAssembly/component-model/blob/main/design/mvp/Explainer.md),
`realloc` is expected to be replaced by "a combination of caller-supplied
buffers and lazy value copying". Shared memory blocks would complement that
for large payloads, where even one copy is too many.

The roadmap from the
[October 2026 component model update](https://www.youtube.com/watch?v=HBq9DgmCfPk)
puts this "ABI v2" with lazy lowering next, as an opt-in ABI option, and the
GC ABI later, before 1.0. DESIGN.md
[discusses what that means for memory blocks](DESIGN.md#outlook-abi-v2-lazy-lowering-and-the-gc-option),
including how a host could serve lazy values from memory blocks by mapping
instead of copying.

## Building and running

Prerequisites: a nightly Rust toolchain with the `wasm32-wasip3` target
(`rustup target add wasm32-wasip3`),
[`wasm-tools`](https://github.com/bytecodealliance/wasm-tools),
[`wac`](https://github.com/bytecodealliance/wac) (`wasm-tools compose` can't connect functions directly inside of a world), and the
submodules (`git submodule update --init --recursive`).

```sh
make run-minimal     # prints "... = 3"
make run-pub-sub     # two subscribers receive values, one per second
make run-complex     # two subscribers print "hello one" ... "hello ten"
make run-topic       # publish and subscribe with types from WIT
make run-topic-c     # the same in C++ and C (needs wasi-sdk)
make run-pool        # recycling buffers, waiting for subscribers
make run-message     # publish and subscribe with a resource lending its contents
make run-partition   # prints one "ok:" line per checked rule
make run-handover    # what a new owner of a block can see
make run-typed       # generated code for lists and records, one "ok:" line per check
make run-typed-c     # the same between C++ and C (needs wasi-sdk, set WASI_SDK_PATH unless it is in /opt/wasi-sdk)
```

`make` builds everything. Each step on its own:

- runtime: `cd runtime && cargo build`; run a component with
  `runtime/target/debug/runtime <component.wasm>`
- minimal example: `cd examples && cargo build --target wasm32-wasip3 -p main -p implementation`,
  then compose `main.wasm` with `implementation.wasm` (see `Makefile`)
- pub-sub: `pub-sub/build-wasm.sh` builds and composes `pub-sub/target/wasm32-wasip3/debug/combined.wasm`
- complex example: `examples/complex/build-wasm.sh` (also builds the pub-sub component)
- partition example: `cd examples && cargo build --target wasm32-wasip3 -p partition`,
  then run `examples/target/wasm32-wasip3/debug/partition.wasm` directly

On `wasm32-wasip3`, Rust's `main` is exported as the asynchronous WASI 0.3
`wasi:cli/run`, so components can wait on streams from `main` with
`wit_bindgen::block_on`. The runtime (wasmtime 52) runs that export, and
falls back to the synchronous 0.2 one for older components.

## Native build option (symmetric ABI)

All crates can also be built as native shared libraries that call each other
directly, using the [symmetric ABI](https://github.com/WebAssembly/component-model/issues/386)
of the wit-bindgen fork (see `wit-bindgen/crates/cpp/DESIGN.md`) instead of
the component model. The same source code compiles for both. In this mode
`pub-sub` also implements `test:shm/exchange` (in-process, no `mmap`), and
`pub-sub/wasi-clocks/native` provides `wasi:clocks`. No wasm runtime is
involved.

The features `canonical` (default) and `symmetric` are mutually exclusive:

```sh
cd pub-sub && cargo run -p subscriber --no-default-features -F symmetric
cd examples && cargo run -p starter --no-default-features -F symmetric
```

The typed example shows that the `shared_memory` option works natively, in all combinations of Rust, C++ and C
(`make test-typed-native`, needs clang). Add `--symmetric` to the options of `wit-bindgen c` or `cpp`, and link with
`libpub_sub.so`, which implements `test:shm/exchange`, see
[`test-native.sh`](examples/typed/test-native.sh). `sizeof` and layout of the data don't change, so 64 bit code
uses 32 bit offsets as well.

Build with `make native` / `make run-native`. `make test` runs all examples in every mode of the host, and natively. Use `cargo run`: it sets the library path
for the shared libraries, while running a binary directly needs
`LD_LIBRARY_PATH`.

## Status and limitations

This is a proof of concept. **Don't use the runtime in production.**

- Both implementations enforce exclusive blocks, write-exclusive/read-shared attachment
  (`busy`), leases and the partition rules, and track valid bytes. Only the
  in-process implementation of the native build also tracks consumed bytes.
  The runtime relies on wasmtime internals to find a guest's linear memory.
- `runtime --detach=keep` leaves blocks accessible after `detach`. This is much
  faster, but only correct components are kept from interfering with each other
  ([details](DESIGN.md#strict-or-permanent-mappings)). With make:
  `make run-typed DETACH=--detach=keep`. Adding `--lease=protect` (`LEASE=--lease=protect`) keeps published data safe
  from a faulty producer ([details](DESIGN.md#protected-leases)).
- `runtime --read-limit=N` limits how many blocks each component can attach for reading at the same time, so that a
  slow subscriber can't use up the pool by keeping messages attached. With `--withdraw-leases` a publisher waiting for a
  buffer also gets back the oldest message nobody has attached ([details](DESIGN.md#limiting-slow-subscribers)).
- `runtime --check=off` doesn't check contents, so the readers do it (for comparisons).
- The host clears old data before others can see it: the rest of the last page at `detach`, and all bytes which don't belong to the
  value at `detach-checked` ([details](DESIGN.md#old-data)). A new owner of a block gets zeros behind the valid bytes
  ([details](DESIGN.md#handing-over-a-block)), except with `runtime --handover=trust`.
- Nobody checks that a [borrowed result](#lending-a-value-borrowt) is dropped before its resource, and it isn't part of the binary format.
- On wasm, a partition that doesn't start or end on a page boundary also
  makes the neighboring bytes in those pages visible to whoever attaches it.
- Mapping replaces the pages of the donated region. Whatever the guest stored
  there before is hidden while a block is attached, which is why storage must
  be dedicated to attachments.
- `examples/bench` is only built for wasm so far.
- Components with a 64 bit memory aren't supported, the generated code refuses to compile for wasm64
  ([details](DESIGN.md#addresses-and-64-bit-memories)).
- `publish` doesn't wait for slow subscribers, they lose the oldest messages. There is no
  option to wait for them instead. Blocking attachments are a planned extension.
- The checked-in bindings under `pub-sub/rust-client/src` and
  `pub-sub/wasi-clocks/src` only ease debugging; `generate!` works equally
  well. Regenerate them with the `generate.sh` scripts.
