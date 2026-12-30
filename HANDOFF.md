# Handoff: GC instructions as views on flat shared memory

Status: 30 December 2026. Written by Claude at the end of a design chat with Christof Petig.
Statements marked (unverified) were not checked against source code. Check them first.

## Goal

A guest reads shared memory blocks with standard Wasm GC instructions (`struct.get`, `array.get`,
`array.len`). The runtime or AoT compiler lowers them to plain loads on flat data. The guest needs
no knowledge of the memory layout, the firmware needs no garbage collector.

WIT defines the types at the interface. The binary layout in the block is fixed (below) and must not
change with the internal representation of references.

## Repositories

| Repo | Role here | Write access |
|---|---|---|
| `cpetig/wasm-shm-test` | shared memory blocks: attach/detach, rights, partitions (`DESIGN.md`) | yes |
| `cpetig/flat-types-rust` | flat list and string types, writer | yes |
| `cpetig/wasm-embedded` | STM32F429 demo: wac, meld, synth, firmware, differential tests | yes |
| `cpetig/wasmtime-adapter`, branch `arm32-size` | Wasmtime fork with the Thumb-2 backend | yes |
| `pulseengine/synth` | AoT compiler, target for the lowering | confirm: direct or fork |
| `pulseengine/meld` | component fusion | only if GC types must survive fusion |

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
5. **Arrays:** a reference is conceptually a handle to an absolute `{address, length}` descriptor.
   Capacity exists only on the producer side.

Proposed by Claude, not yet confirmed by Christof:

- Zero all padding and unused slots, because blocks cross trust boundaries.
- Keep the descriptor in registers (two values) inside a component, and create it in memory only
  where it leaves the function. This is safe while `ref.eq` is rejected, because address and length
  of an array never change.
- Verify blocks from untrusted producers once, then keep them read-only.

## Open decision, ask Christof first

**Must `detach` revoke views?** If yes, use handles at component boundaries from the start:
`detach` sets the length to 0, the descriptor must stay valid memory, and compiled code must reload
it after every call or await. If components are trusted, two values are enough.

## Code in this bundle

`gcview.mjs` is a wasm-to-wasm pass, `test.mjs` its tests (`node test.mjs`, Node 22+, no
dependencies). See `README.md` for accepted modules. Tested: 600 random values give the same results
as V8's real GC, the slide dumps read correctly, and corrupted blocks accepted by the verifier never
read out of bounds. **Not tested: synth, meld, the board.**

**Known defect:** the pass treats every `(array T)` as a pair. Bounded and fixed-length lists have
the same GC type but another layout, so they would be read incorrectly.

## Next steps

1. Run `node test.mjs`, then compile `consumer.lowered.wasm` with synth's multi-memory path.
2. Switch the pass to two-value array references. It needs the WIT type of each field, because the
   GC type alone doesn't tell the three list layouts apart. Functions returning arrays need
   multi-value; add it to synth if missing.
3. Add the other list layouts:
   - `list<T, N>`: N inline elements, constant length.
   - `list<T, ..N>`: length in the smallest unsigned integer that holds N, padding to the element
     alignment, N inline slots. Alignment is the larger of the two. Check N = 256 in the PR.
4. `flat-types-rust`: add alignment padding, u16 and u32 indexes, and `#[repr(C)]` on `Vec` and
   `String` headers.
5. Lower the GC instructions directly in synth, using the pass as the reference in a differential
   test. A reference can be an ordinary i32 value: no stack maps, no barriers.
6. Measure on the board against the `p3` path, which pays for lists and records today.

Later: variants, options, writing (`struct.new`, `array.new*`), porting the pass to Rust
(`wasmparser`, `wasm-encoder`).

## Traps

- **Null on the STM32F4:** address 0 is normally readable, so a null load doesn't fault. The profile
  accepts only non-null references.
- **CCM:** DMA can't reach it, and the linear memory is there now. Blocks for DMA go to SRAM or SDRAM.
- **Unaligned data:** `LDRD` and `VLDR` fault on the M4. With `--unaligned`, check that synth
  respects the alignment hint (unverified).
- **Relocations:** the pass changes code offsets and rejects `--emit-relocs` modules, which meld
  needs. Start with a single module, or teach the pass to update relocations.
- **synth and GC:** a synth PR reported 0 of 16 GC spec files passing at v0.62. Newer versions are
  unverified.
- **Copy-on-write for lazy values:** with `MAP_PRIVATE`, pages the receiver hasn't written may still
  show later writes by the producer. The block must stay unwritten while mapped.
- **Partitions:** a parent can still write to a range it handed out. Read-only guarantees need that
  rule settled in `wasm-shm-test`.

## Suggested changes to `wasm-shm-test/DESIGN.md`

- The outlook says the GC option doesn't change whether values are copied between components. PR #773
  now requires reusing immutable GC objects if both sides use the GC ABI, the string encoding
  matches and the type contains no handles.
- Add a one-way `freeze`: read-only until the last handle is dropped.
- Mention page faults, TLB flushes and a break-even size next to "0 copies" in the cost table.

## References

- GC canonical ABI: https://github.com/WebAssembly/component-model/pull/773 (open in December 2026)
- Bounded lists: https://github.com/WebAssembly/component-model/pull/640 (open)
- Flat data: https://github.com/WebAssembly/component-model/issues/398
- To check in #773: GC storage types for `bool`, `char` and flags (unverified: `bool` as `i8`)
