# Proposal: a shared memory option for the canonical ABI

*Draft for discussion, nothing here is agreed on. The background is in
[DESIGN.md](https://github.com/cpetig/wasm-shm-test/blob/main/DESIGN.md), everything marked "tested" runs in
[wasm-shm-test](https://github.com/cpetig/wasm-shm-test).*

## Summary

Lists and strings can be passed between components in **memory blocks** owned by the host, instead of being copied
from one linear memory into another. The WIT type of the function doesn't change. Each side chooses this with a canonical
option, and if only one side does, the host copies.

This keeps components shared-nothing: a block has exactly one owner, and sharing its contents needs an immutable **lease**. While
somebody has one nobody can write, so a receiver can't distinguish the data from a copy.

It also works without any change of WIT. A small addition is useful though: a method returning **`borrow<T>`** lends a value of its
resource, instead of returning a copy.

[#568](https://github.com/WebAssembly/component-model/issues/568) asks whether mappable memory could switch from mutable to
immutable, and whether sub-ranges could be handled independently. Leases and partitions are a tested answer to both.

## Why

- **Large data over several hops:** camera images, tensors, DMA buffers. Every component forwarding the data copies it today.
- **One publisher, several subscribers:** one buffer for all of them.
- **Nested data:** a `list<string>` needs an allocation per string today. In a block the receiver reads it in place.
- **Small devices:** no allocation in the receiver, and it works with an MPU or without any memory protection.

It doesn't help with small arguments or a single hop with plain data, see [Measurements](#measurements).

## Memory blocks

A block is a resource of the host. Its bytes are outside of every linear memory until somebody attaches it.

| operation | meaning |
| - | - |
| `attach(write)` | make it accessible in linear memory, exclusively |
| `attach(read)` | the same for reading, shared |
| `detach(valid)` | give up access, the writer tells how many bytes are valid |
| `lease` | publish the valid bytes: a handle of a different type, which only allows reading. It can be cloned |
| `clear` | forget the contents, for example before handing over an empty block |
| `read` | copy the valid bytes instead of attaching the block |
| `create-partition` | a sub-range as a block of its own, partitions of a block can't overlap |
| `released` | async: wait until the owner can write again |

```mermaid
stateDiagram-v2
    [*] --> Free
    Free --> Writing: attach(write)
    Writing --> Free: detach(valid)
    Free --> Free: clear, or hand over
    Free --> Leased: lease
    Leased --> Leased: attach(read), read, clone, forward
    Leased --> Free: last lease dropped
    note right of Leased: attach(write) fails with busy
```

- **One owner.** There is a single handle for a block, which can move to another component. So its owner can rely on being the only one.
- **Exclusive writer or shared readers**, for each byte. A partition takes its range away from the parent.
- **The owner keeps the storage.** The receiver of a lease doesn't own the memory. After the last lease is dropped the owner can
  reuse the block, so a pool needs no further bookkeeping.
- **No old data.** If a block moves, the new owner sees the valid bytes and zeros behind them. The host only clears what a different
  component has written, so a block used for results again and again costs nothing.
- **Mapping isn't required.** A host may map pages, open an MPU region, return an address the component can already reach, or
  copy at `attach` and `detach`. Correct components can't tell the difference (mapping and permanent mapping are tested, copying at
  `attach` and an MPU aren't).

## The canonical option

`shared-memory` on `canon lift` or `canon lower`. For

```wit
summarize: func(readings: list<reading>, threshold: f32) -> list<string>;
```

the core signatures would be

```wat
;; canon lower: arguments, an empty block, address for `result<memory-block, overflow>`
(func (param $readings i32) (param $threshold f32) (param $buffer i32) (param $ret i32))
;; canon lift: returns the address of the result
(func (param $readings i32) (param $threshold f32) (param $buffer i32) (result i32))
```

Handles are always `i32`. With a 64 bit memory the addresses (`$ret`, and the result of the lifted function) are `i64`.

- **Parameters** which contain a list or string become a borrowed handle of a lease, one for each parameter. All others
  are passed as before.
- **Results:** the caller hands over an empty block, the callee returns a block with the result. This can be any block, and there is no
  order: both sides manage blocks in pools, and the callee can fill the one of this call in advance for the next. The result of the
  core function is `result<memory-block, overflow>`:

  ```wit
  record overflow {
      unused: memory-block,  // so the caller doesn't lose one
      required: u32,         // a block of this size is sufficient
  }
  ```

  An overflow means that the call didn't happen, the callee reports it before any side effect. So generated code repeats the call
  with a larger block, and the user doesn't notice. Functions which take ownership of a handle, stream or future can't be repeated. They
  return just a `memory-block`, and the callee has to allocate one if necessary.
- **Streams and futures** of such types: each element is a lease, so that several subscribers can share it.
- **Layout:** for all components the layout of the canonical ABI for 32 bit memories, except that the pointer of a list or string is an
  unsigned offset from its own position, always forward ([#398](https://github.com/WebAssembly/component-model/issues/398)).
  Blocks start at a multiple of 8 bytes. So the data is independent of its address. The data of different lists and strings
  must not overlap, and the offset of an empty one is ignored.
- **Different memories:** the layout doesn't depend on the component, so one with a 64 bit memory can share a block with one with a 32 bit
  memory. In linear memory a list takes 8 or 16 bytes, so these two always need a copy.
- **The callee decides about access.** It can attach, copy or only forward an argument.

### Lending a value: `borrow<T>`

A result belongs to the caller, which can modify it. So existing data would have to be copied, for example the latest image of a camera. A
different marker in WIT avoids this, and tells how long the data stays valid:

```wit
resource camera {
    latest: func() -> borrow<image>;
}
```

- **Meaning:** the caller can read the value, and drops it before the resource. With shared memory this is a lease, without any buffer of the
  caller. Otherwise it is a copy, so each side can still choose.
- **Languages:** in Rust the result has the lifetime of `&self`, in C and C++ this is a documented rule. Without support for it the
  generators return a copy. With the GC ABI it would be the same as the result `T`, which is immutable and kept alive by the collector.
- **Publish and subscribe in plain WIT:** `stream<message>`, with a resource `message` lending its contents. Several messages can refer to the same
  data, and dropping the last one returns the buffer to the publisher.
- **Limits:** only for methods, and for values without handles. [#615](https://github.com/WebAssembly/component-model/issues/615) discusses
  borrows in results and the difficulties of handles inside of them, `-> borrow<list<u8>>` was proposed in
  [#369](https://github.com/WebAssembly/component-model/issues/369).

Results and borrowed results are different in WIT, so nobody has to check whether a block is unique.

### Different options on both sides

| caller | callee | host |
| - | - | - |
| shared | shared | passes the handle |
| shared | linear memory | copies from the block into `realloc`ed memory |
| linear memory | shared | copies into a block |
| shared | GC ([#773](https://github.com/WebAssembly/component-model/pull/773)) | creates GC objects from the block. A result goes to the block of the caller, or to a larger one |
| GC | shared | copies into a block. It supplies the buffer for a result, creates GC objects from it, and drops or reuses the block |

With GC an overflow isn't visible to the component: for a caller the host repeats the call, and a callee has already returned when the size is
known, so the host returns a larger block.

### Validation

The host checks the contents once, when a lease crosses a component boundary: offsets, alignment, discriminants, `bool`, `char` and
UTF-8. As a lease can't change, the result stays true, and the host can remember it for the next hop. A `list<u8>` needs only
one bounds check. As data can't overlap, the time is limited by the size of the block.

This order matters: **first prevent changes, then verify, then use.** The prototype checks when the writer detaches the block,
after removing its writable mappings. Its blocks have no type, so the writer passes a description, and the reader asks
whether the block was checked as the type it expects.

## Security and isolation

How strictly the host enforces the rules is a decision of the system, for example for components of mixed criticality. It
changes neither the ABI nor the compiled components. The prototype has these options, all tested with deliberately faulty components:

| fault | countermeasure |
| - | - |
| writes to a buffer after publishing it | the host removes all writable mappings at `lease` |
| keeps many messages attached | a limit for blocks attached for reading: `attach` fails with `busy`, `read` still works |
| writes to a block after handing it over | the same when the new owner attaches it |
| keeps leases without attaching them | the host may withdraw a lease which isn't attached, when the owner waits for the buffer |

Withdrawing a lease makes it differ from a value: a later `attach` or `read` fails. It is needed for untrusted subscribers of a stream. The
arguments of a call must not be withdrawn before the call returns, and a borrowed value not before its resource is dropped.

## Measurements

One Linux machine, prototype on Wasmtime 52 with `mmap`, µs, ranges of several runs. The caller creates a list, the callee reads all of
it. *Strict* changes the mapping at each `attach` and `detach`, *permanent* leaves it in place.

| size | `list<u64>`: copy | strict | permanent | `list<string>`: copy | strict | permanent |
| - | - | - | - | - | - | - |
| 4 KiB | 0.7 | 14 | 3.5 | 11 - 12 | 19 | 8.4 - 8.7 |
| 64 KiB | 7.9 | 53 | 8.2 | 169 - 181 | 131 - 133 | 85 - 89 |
| 1 MiB | 124 - 129 | 284 - 289 | 87 | 2749 - 2886 | 1510 - 1522 | 1318 - 1341 |

The callee returns a `list<u64>`, and the caller reads it. `borrow` lends an existing one:

| size | copy | strict | permanent | `borrow`, strict | `borrow`, permanent |
| - | - | - | - | - | - |
| 4 KiB | 0.7 | 14 | 3.8 | 3.0 | 2.3 |
| 64 KiB | 8.4 | 54 | 8.5 | 16 | 4.2 |
| 1 MiB | 196 - 282 | 228 - 232 | 88 | 75 - 76 | 34 |

For one hop with plain data, changing the mapping isn't faster than the copy at any size. Shared memory pays off with nested data, with
several hops or readers, with borrowed values, or with permanent mappings. That is why this should be an option and `read` a part of it.

## Relation to other proposals

- **Lazy lowering ([#383](https://github.com/WebAssembly/component-model/issues/383)):** both let the receiver decide where data goes,
  after it knows the size. A lazy value backed by a lease could be mapped instead of copied, so a lease could be one
  representation of a lazy value.
- **Caller-provided buffers ([#369](https://github.com/WebAssembly/component-model/issues/369)):** the empty block above is one. The
  difference is that it changes its owner, so the callee can return a different one.
- **Mappable memory (#568):** `attach` could be specified as `memory.map` once core wasm has it. Until then it needs the
  engine: the prototype changes the mapping of linear memory from the host. #568 suggests a uniquely owned value which is
  handed over, a block is one. A lease adds that the writer gets its storage back, and that several readers share it.
- **Borrows in results ([#615](https://github.com/WebAssembly/component-model/issues/615)):** there it is about handles. A borrowed value needs the same
  rule for its end, which is after the call.
- **GC ABI ([#773](https://github.com/WebAssembly/component-model/pull/773)):** both share data by not changing it, check it once, and exclude
  values with handles. A mapping can't become a GC object, so the host would create these from a lease, and drop it immediately, as
  the collector has no fixed time for this ([#752](https://github.com/WebAssembly/component-model/issues/752)). Guests which only read don't
  need this copy: an experiment compiles GC instructions into loads from a block, for the canonical types of #773
  ([gcview](https://github.com/cpetig/wasm-shm-test/tree/main/gcview), tested on a Cortex-M4 as well).

## Open points

1. **Built-ins.** `attach`, `read` and donating address space refer to a linear memory, so they should be canonical built-ins with a `memory`
   option. Then an address is an `i32` or `i64` of the core function, depending on this memory, as for the existing built-ins. WIT has no type for
   it, [and doesn't need one](https://github.com/WebAssembly/component-model/issues/22#issuecomment-3628116702): blocks and leases are handles,
   and no address leaves the component. In the prototype these are functions of a host interface, which use internals of the engine, and a handle as
   the address. This can't work with 64 bit memories. Which names and signatures should the built-ins have?
2. **The end of a borrow.** A resource can't be dropped while it is lent to a call, this has to last until the caller drops a borrowed
   result. The prototype doesn't check it. Should functions which aren't methods be able to lend something, for example of an argument?
3. **Handles inside of the data.** The index of a resource or stream is only valid in one component. Exclude such types at first?
4. **`stream<list<T>>`** is a stream of leases in the prototype. How does this fit to the existing buffers of streams?
5. **Padding and leftovers.** A reused block still contains old data in padding and after the valid bytes, up to the end of
   the page. In the prototype the host clears both when the writer detaches, and the rest for a new owner. Should this be required?
6. **Page size.** Locks are per byte, protection is per page. Should partitions between components be page aligned?
7. **Large blocks.** Sizes and offsets are `u32`, also with 64 bit memories. This is sufficient, as the canonical ABI limits each list to less than
   256 MiB for all memories. Should the layout be prepared for more?

## State of the prototype

- **Tested:** blocks, leases, partitions and pub-sub on Wasmtime/Linux, and without isolation as native code. A `shared_memory` option of a
  [wit-bindgen fork](https://github.com/cpetig/wit-bindgen/tree/shared-memory) for Rust, C++ and C generates the signatures above, as handles of a
  host resource and not as a canonical option. `borrow<T>` needs a
  [fork of wit-parser](https://github.com/cpetig/wasm-tools/tree/symmetric), there is no binary encoding.
- **Missing:** the canonical option itself, 64 bit memories, and copying between different options. This includes languages with a garbage collector: apart from the
  experiment above this is only a [design](https://github.com/cpetig/wasm-shm-test/blob/main/DESIGN.md#languages-with-a-garbage-collector).

## Questions

- Is an immutable lease an acceptable way to share memory without giving up shared-nothing?
- Is `borrow<T>` as the result of a method a useful addition to WIT, even without shared memory?
- Should this be a separate option, or a representation of lazy values in the next version of the ABI?
- Would blocks as built-ins be useful on their own, before the canonical option exists?
