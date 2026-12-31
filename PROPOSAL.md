# Proposal: a shared memory option for the canonical ABI

*Draft for discussion, nothing here is agreed on. The background is in
[DESIGN.md](https://github.com/cpetig/wasm-shm-test/blob/main/DESIGN.md), everything marked "tested" runs in
[wasm-shm-test](https://github.com/cpetig/wasm-shm-test).*

## Summary

Lists and strings can be passed between components in **memory blocks** owned by the host, instead of being copied
from one linear memory into another. The WIT type of the function doesn't change. Each side chooses this with a canonical
option, and if only one side does, the host copies.

This keeps components shared-nothing: data is published as an immutable **lease**. While somebody can see it nobody can
write to it, so a receiver can't distinguish it from a copy.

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
| `lease` | publish the valid bytes: a new read-only handle |
| `read` | copy the valid bytes instead of attaching the block |
| `create-partition` | a sub-range as a block of its own, partitions of a block can't overlap |
| `released` | async: wait until the owner can write again |

```mermaid
stateDiagram-v2
    [*] --> Free
    Free --> Writing: attach(write)
    Writing --> Free: detach(valid)
    Free --> Leased: lease
    Leased --> Leased: attach(read), read, clone, forward
    Leased --> Free: last lease dropped
    note right of Leased: attach(write) fails with busy
```

- **Exclusive writer or shared readers**, for each byte, no matter which handle is used.
- **The owner keeps the storage.** A receiver owns the lease, not the memory. After the last lease is dropped the owner can
  reuse the block, so a pool needs no further bookkeeping.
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
;; canon lower: arguments, result buffer, address for the `returned` variant
(func (param $readings i32) (param $threshold f32) (param $buffer i32) (param $ret i32))
;; canon lift: returns the address of the `returned` variant
(func (param $readings i32) (param $threshold f32) (param $buffer i32) (result i32))
```

- **Parameters** which contain a list or string become a borrowed handle of a lease, one for each parameter. All others
  are passed as before.
- **Results:** the caller lends a buffer, exclusively for the duration of the call. The callee answers with

  ```wit
  variant returned {
      in-place,              // written to the buffer of the caller
      other(memory-block),   // a lease of something else
      overflow(u32),         // no result, a buffer of this size is sufficient
  }
  ```

  `other` is what makes forwarding free: the callee returns data which exists already, for example from upstream. It is
  also the normal reaction to a buffer which is too small, because calling again would repeat the side effects.
- **Layout:** the layout of the canonical ABI for 32 bit memories, except that the pointer of a list or string is an
  unsigned offset from its own position, always forward ([#398](https://github.com/WebAssembly/component-model/issues/398)).
  Blocks start at a multiple of 8 bytes. So the data is independent of its address. The data of different lists and strings
  must not overlap, and the offset of an empty one is ignored.
- **The callee decides about access.** It can attach, copy or only forward an argument.

### Different options on both sides

| caller | callee | host |
| - | - | - |
| shared | shared | passes the handle |
| shared | linear memory | copies from the block into `realloc`ed memory |
| linear memory | shared | copies into a block |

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
| keeps leases without attaching them | the host may withdraw a lease which isn't attached, when the owner waits for the buffer |

Withdrawing a lease makes it differ from a value: a later `attach` or `read` fails. It is needed for untrusted subscribers of a stream. The
arguments of a call must not be withdrawn before the call returns.

## Measurements

One Linux machine, prototype on Wasmtime 46 with `mmap`, µs, ranges of several runs. The caller creates a list, the callee reads all of
it. *Strict* changes the mapping at each `attach` and `detach`, *permanent* leaves it in place.

| size | `list<u64>`: copy | strict | permanent | `list<string>`: copy | strict | permanent |
| - | - | - | - | - | - | - |
| 4 KiB | 1.5 - 2.6 | 21 - 30 | 4.0 - 6.6 | 17 - 32 | 28 - 40 | 7.3 - 13 |
| 64 KiB | 12 - 24 | 118 - 122 | 10 - 16 | 253 - 511 | 155 - 235 | 60 - 107 |
| 1 MiB | 310 - 620 | 508 - 941 | 137 - 191 | 4531 - 7700 | 2113 - 2575 | 976 - 1744 |

For one hop with plain data, changing the mapping is slower than the copy at every size. Shared memory pays off with nested data, with
several hops or readers, or with permanent mappings. That is why this should be an option and `read` a part of it.

## Relation to other proposals

- **Lazy lowering ([#383](https://github.com/WebAssembly/component-model/issues/383)):** both let the receiver decide where data goes,
  after it knows the size. A lazy value backed by a lease could be mapped instead of copied, so a lease could be one
  representation of a lazy value.
- **Caller-provided buffers ([#369](https://github.com/WebAssembly/component-model/issues/369)):** the result buffer above is one. The
  difference is `other`, returning a different buffer.
- **Mappable memory (#568):** `attach` could be specified as `memory.map` once core wasm has it. Until then it needs the
  engine: the prototype changes the mapping of linear memory from the host. #568 suggests a uniquely owned value which is
  handed over. A block adds that the writer gets its storage back, and that several readers share it.
- **GC ABI ([#773](https://github.com/WebAssembly/component-model/pull/773)):** a mapping can't become a GC object, so a GC language uses
  `read`. For read-only access an experiment compiles GC instructions into loads from a block
  ([gcview](https://github.com/cpetig/wasm-shm-test/tree/main/gcview), tested on a Cortex-M4 as well).

## Open points

1. **Built-ins or resource?** `attach`, `read` and donating address space refer to a linear memory. In the prototype they are functions of a
   host interface, which only works by using internals of the engine. They should be canonical built-ins with a `memory` option.
2. **Exclusive borrow.** A callee must not keep the lent result buffer, for example with `clone`. This needs a rule in the
   canonical ABI.
3. **Handles inside of the data.** The index of a resource or stream is only valid in one component. Exclude such types at first?
4. **`stream<list<T>>`** is a stream of leases in the prototype. How does this fit to the existing buffers of streams?
5. **Padding and leftovers.** A reused block still contains old data in padding and after the valid bytes, up to the end of
   the page. In the prototype the host clears both when the writer detaches. Should this be required?
6. **Page size.** Locks are per byte, protection is per page. Should partitions between components be page aligned?
7. **64 bit memories** need wider sizes, and perhaps a second layout.

## State of the prototype

- **Tested:** blocks, leases, partitions and pub-sub on Wasmtime/Linux, and without isolation as native code. A `shared_memory` option of a
  [wit-bindgen fork](https://github.com/cpetig/wit-bindgen/tree/shared-memory) for Rust, C++ and C generates the signatures above, as handles of a
  host resource and not as a canonical option.
- **Missing:** the canonical option itself, copying between different options, languages with a garbage collector.

## Questions

- Is an immutable lease an acceptable way to share memory without giving up shared-nothing?
- Should this be a separate option, or a representation of lazy values in the next version of the ABI?
- Would blocks as built-ins be useful on their own, before the canonical option exists?
