# Handoff: GC instructions as views on flat shared memory

Status: 30 December 2026. Written by Claude at the end of a design chat with Christof Petig.
The statements first marked (unverified) were checked on the same day against the sources: synth
`main` `5b0b5313` (0.92.2), component-model PR #773 at `e2eac9d` and PR #640 at `1fb578e`. Updated on 2 January 2027: variants, lists
with a fixed length, and the check by WIT type.

## Goal

A guest reads shared memory blocks with standard Wasm GC instructions (`struct.get`, `array.get`,
`array.len`). The runtime or AoT compiler lowers them to plain loads on flat data. The guest needs
no knowledge of the memory layout, the firmware needs no garbage collector.

WIT defines the types at the interface. The binary layout in the block is fixed (below) and must not
change with the internal representation of references.

## Repositories

| Repo | Role here | Write access |
|---|---|---|
| `cpetig/wasm-shm-test` | shared memory blocks: attach/detach, rights, partitions (`DESIGN.md`), and this directory | yes |
| `cpetig/flat-types-rust` | flat list and string types, writer | yes |
| `cpetig/wasm-embedded` | STM32F429 demo: wac, meld, synth, firmware, differential tests | yes |
| `cpetig/wasmtime-adapter`, branch `arm32-size` | Wasmtime fork with the Thumb-2 backend | yes |
| `pulseengine/synth` | AoT compiler, target for the lowering | fork (`cpetig/synth`) and pull requests, no direct push |
| `pulseengine/meld` | component fusion | fork (`cpetig/meld`), only needed if GC types must survive fusion |

`wasm-embedded` also expects a Wasmtime checkout at `../wasmtime` and wohl, relay and WAMR in
`~/extsrc` (see its README and `scripts/setup.sh`).

## Settled

1. **List and string pair:** `{delta, length}`, both IDX (u8, u16 or u32), little-endian, unsigned.
   `delta` is relative to the address of the pair itself. Confirmed by the byte dumps in the
   September 2024 slides, which are tests here.
2. **Nesting:** records, and the pairs of nested lists, are stored inline in their parent.
3. **Alignment:** as in the component model's canonical ABI. The pair aligns to IDX. Blocks and
   partitions must start at a multiple of 8.
4. **Records:** a reference is the address of the record.
5. **Arrays:** a reference is two values, the absolute address of the elements and the length, as the
   canonical ABI passes a list. Capacity exists only on the producer side.
6. **`detach` doesn't revoke views** (Christof, 30 December 2026). Fault isolation is added at the system
   level where it is needed, the canonical ABI stays the same. See "Mixed criticality".

Proposed by Claude, not yet confirmed by Christof:

- Zero all padding and unused slots, because blocks cross trust boundaries.
- Verify blocks from untrusted producers once, then keep them read-only.

## Mixed criticality

Moved to [`../DESIGN.md`](../DESIGN.md#mixed-criticality). For compiled views it means: `--safety-bounds software`
isn't enough between levels, because `blocks` holds the blocks of all components, and a block from a less
critical producer has to be a protected lease first, is then verified, then read.

## Code in this bundle

`gcview.mjs` is a wasm-to-wasm pass, `test.mjs` its tests (`node test.mjs`, Node 22+, no
dependencies). See `README.md` for accepted modules. Tested: 600 random values give the same results
as V8's real GC, the slide dumps read correctly, and corrupted blocks accepted by the verifier never
read out of bounds.

`synth-test.mjs` compiles the lowered module with synth and runs the Thumb-2 code in QEMU: 33,313
calls give the same results and traps as V8, for all three index widths, aligned and unaligned data,
`--safety-bounds none` and `software`. With `software` this includes corrupted blocks and wild
references. **Not tested: meld.**

The same 33,313 calls (10,078 of them trap) give the same results on an STM32F429I-DISC1, 2026-12-30, synth 0.92.2:
`BOARD=1 node synth-test.mjs`. It overwrites the firmware of the board, so save it before:
`probe-rs read --chip STM32F429ZITx -f binary -o backup.bin b32 0x08000000 524288`.

Cycles for a list of 8 readings with 12 samples each (504 bytes, 32 bit indexes, aligned), at 16 MHz without
flash wait states. The numbers for wasm include the call through the trampoline which sets R9 to R11, about 60 cycles. C is
`board.c`, reading the same block with `gcc -O2`:

| | synth, `none` | synth, `software` | C |
|---|---|---|---|
| `count` (does nothing) | 65 | 65 | 19 |
| `sum_samples`, 96 samples | 5364 | 6284 | 692 |
| `hottest`, 8 readings | 818 | 898 | 137 |
| `name_len` | 139 | 153 | 25 |
| `name_byte` | 162 | 182 | 38 |
| `time` | 98 | 104 | 25 |
| `door` | 91 | 99 | 25 |

Copying the block takes 912 cycles. The view needs no copy, but loops are about 6 to 9 times slower than C. This comes from
synth's code: locals stay on the stack and are loaded again for each use, and every comparison is first stored as 0 or 1. The
pass adds one check of the index per element, which `sum_samples` has already done itself.

**Alignment** matters little. The same code reading the block at an odd address needs 5492 instead of 5364 cycles for `sum_samples`
(2 %) and 102 instead of 98 for `time`. Relying on alignment synth could use `LDRD` for an `i64` and `VLDR` for an `f32`, which saves
about one cycle each. Removing the second check of the index and keeping locals in registers would save much more.

**Since 2 January 2027** the pass supports variants and lists with a fixed length, and `checkBlock` checks the WIT type. Tested with V8's real GC:
6 blocks written by `flat-types-rust` (among them `reading` and `table` of `examples/typed`), and 3200 random values of 400 random types. 1800 damaged blocks get
the same verdict as in Rust.

The same with synth 0.92.2, `synth-test.mjs` has three suites (names as arguments select some of them):

| suite | guest | QEMU | board |
|---|---|---|---|
| `readings` | `consumer.wat`, see above | 33,313 calls | 33,313 calls |
| `samples` | `variants.wat`: a `variant`, an `option` and a `list<f32, 3>`, with all kinds of casts | 42,644 calls | 42,644 calls |
| `random` | generated guests which read each part of a random type | 240 types, 10,955 calls | 24 types, 1000 calls |

All of them have the same results and traps as V8. `random` only reads verified blocks, and has no `f64`: synth refuses it
for the Cortex-M4F, whose FPU has single precision. `TYPES=n` changes the number of types for each of the 12 configurations.

Cycles for a list of 8 samples (471 bytes, copying it takes 742 cycles), measured as above. `table` to `on_fail` are different ways to find out the case of a
variant with 5 cases, here it is the fourth one:

| | synth, `none` | synth, `software` | C |
|---|---|---|---|
| `kind`: only the discriminant | 135 | 141 | 26 |
| `table`: `br_table` and `ref.cast` | 224 | 248 | 40 |
| `test`: a chain of `ref.test` | 272 | 315 | 40 |
| `on_cast`: a chain of `br_on_cast` | 241 | 275 | 40 |
| `on_fail`: a chain of `br_on_cast_fail` | 458 | 492 | 40 |
| `comment_len`: `option<string>` | 132 | 151 | 29 |
| `message_byte` | 190 | 214 | 39 |
| `time` | 160 | 171 | 30 |
| `position`: element of a `list<f32, 3>` | 115 | 121 | 29 |
| `all`: `table` for 8 samples | 1541 | 1744 | 209 |

`on_fail` looks up the sample again for each case, so its number isn't just the price of the cast. The time of `table` doesn't depend on the case, the
chains get longer with each one. The loop is about 7 to 8 times slower than C, as with the other types.

Lists with a fixed length have the same GC type as other lists. The layout is known for each field and element by the schema, and the pass rejects
types which would need both. The reasons are in [DESIGN.md](../DESIGN.md#languages-with-a-garbage-collector). There is no adapter yet, it has to check
the length of a returned `list<T, N>`. Bounded lists are still missing, they aren't part of the schema.

## Result with synth

`synth compile consumer.lowered.wasm --target cortex-m4f --relocatable --all-exports` compiles all 8
functions, with the installed 0.91.0 and with 0.92.2. `.text` is 904 bytes with `--safety-bounds none`
and 1108 with `software` (1096 and 1632 when an array reference was the address of its pair, because
every access read the pair again). `blocks` is memory 1: the embedder places the section `.synth.wasm_mem_1`
(64 KiB, aligned to 64 KiB), its address is the symbol `__synth_wasm_data_1`.

What synth refuses, always with an error and never with wrong code:

| Case | Result |
|---|---|
| `--safety-bounds mask` | all functions: not lowered for memory 1 |
| `--safety-bounds mpu` | needs `--embedder-mpu`, the firmware has to program the regions |
| self-contained image (no `--relocatable`) | several memories need `--relocatable` |
| `cortex-m3`, `cortex-m4` | only `hottest`: `f32` needs an FPU target |
| RISC-V and AArch64 backends | no support for several memories |
| functions returning two values | neither calls nor exports (synth #1450), see step 2 |
| `consumer.wasm`, not lowered | all functions: `array.get`, `array.get_u` and `array.len` are unknown |

With `none` there is no protection at all, so only verified blocks and trusted references may be used.

## Next steps

1. Done: `node test.mjs`, and `consumer.lowered.wasm` with synth's multi-memory path (see above).
2. Done: two-value array references. synth has no multi-value, so a function returning just an array
   returns the address, and the length in the exported global `view_len`, which the caller reads
   right after the call. A host function returning an array has to set it. An array among several results
   uses multi-value, which V8 runs and synth refuses.
3. Done for `list<T, N>`: N inline elements, constant length. The WIT type comes from the schema. Still missing:
   - `list<T, ..N>`: length in the smallest unsigned integer that holds N, padding to the element
     alignment, N inline slots. Alignment is the larger of the two. PR #640 agrees, except for the width of the
     length: `varint_type` uses `ceil(log2(N)/8)`, which gives 1 byte for N = 256 and 2 bytes for
     N = 65536, too small for a full list. This looks like a bug in the PR (the formula is
     right for discriminants, which only go up to N - 1). Settle it there before implementing these N.
4. Done in `flat-types-rust` on `main`: alignment padding, u16 and u32 indexes, `#[repr(C)]` headers. It pads by the memory
   address, so the block has to be aligned while writing. The host sets the padding to zero in `detach-checked`.
5. Lower the GC instructions directly in synth, using the pass as the reference in a differential
   test. A reference can be an ordinary i32 value: no stack maps, no barriers.
6. Measured on the board (see above), but not yet against the `p3` path, which pays for lists and records today.

Later: writing (`struct.new`, `array.new*`), porting the pass to Rust
(`wasmparser`, `wasm-encoder`).

## Traps

- **Null on the STM32F4:** address 0 is normally readable, so a null load doesn't fault. The profile
  accepts only non-null references.
- **CCM:** DMA can't reach it, and the linear memory is there now. Blocks for DMA go to SRAM or SDRAM.
- **Unaligned data:** `LDRD` and `VLDR` fault on the M4. synth ignores the alignment hint, the objects with
  and without `--unaligned` are identical, but this is safe today (also tested on the board): it reads linear memory
  only with `LDR`, `LDRH` and `LDRB` (an `i64` or `f64` as two words, an `f32` through a core register) and uses `VLDR`
  only for its stack. The core must allow unaligned access (`CCR.UNALIGN_TRP` = 0, the reset value). A
  future optimization in synth could break this, so keep `synth-test.mjs` or an upstream test for it.
- **Types are gone after the pass:** a view is an `i32`, so each check of a type at run time or while linking accepts integers too. The pass rejects indirect
  calls of functions with views (found by `hostile-test.mjs`, 2 January 2027), and the host has to compare imports and exports before the pass. Lowering GC
  instructions in synth itself needs the same: compare the original types in `call_indirect`.
- **Relocations:** the pass changes code offsets and rejects `--emit-relocs` modules, which meld
  needs. Start with a single module, or teach the pass to update relocations.
- **synth and GC:** still nothing in 0.92.2. Its census (`docs/status/SPEC_FAMILY_CENSUS.md`) lists 0 of
  16 GC spec files as complete and 2 as partial on ARM. It decodes and validates GC types, but no backend
  lowers a GC instruction.
- **Copy-on-write for lazy values:** with `MAP_PRIVATE`, pages the receiver hasn't written may still
  show later writes by the producer. The block must stay unwritten while mapped.
- **Partitions:** solved. A parent can't be used while it has partitions, and nobody can write while there is a lease.

## Suggested changes to [`../DESIGN.md`](../DESIGN.md)

- Done: the section [Languages with a garbage collector](../DESIGN.md#languages-with-a-garbage-collector). Between components with the GC ABI
  immutable objects are reused if the string encoding matches (only relevant if the type contains strings) and the type contains no handles,
  streams, futures or error contexts. An outer object which can't be reused may still contain reused inner ones.
- Done: a section about mixed criticality. Instead of a one-way `freeze` the host protects leases, which needs
  no new function (`--lease=protect` in the runtime).
- Mention page faults, TLB flushes and a break-even size next to "0 copies" in the cost table.

## References

- GC canonical ABI: https://github.com/WebAssembly/component-model/pull/773 (open in December 2026)
- Bounded lists: https://github.com/WebAssembly/component-model/pull/640 (open)
- Flat data: https://github.com/WebAssembly/component-model/issues/398
- GC storage types in #773 (`gc_storage_type`): `bool`, `s8` and `u8` are `i8`, `s16` and `u16` are `i16`,
  `char` is `i32`, `flags` are the smallest of `i8`, `i16` and `i32` that fits, enums like their
  discriminant. The sizes match the flat layout.
