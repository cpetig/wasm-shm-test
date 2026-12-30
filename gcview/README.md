# gcview: GC instructions as a view on flat shared memory

`gcview.mjs` rewrites a core module that reads its data through standard Wasm GC instructions into
one that reads flat data (component-model#398, layout of `flat-types-rust`) from a separate memory,
exported as `blocks`. The output has no GC types or instructions, but does need multi-memory if the
module already has a memory.

    node test.mjs                                          # all tests, needs Node 22+
    node gcview.mjs in.wasm out.wasm [--index 1|2|4] [--unaligned]

`--index` is the width of `delta` and `length` (default 4). `--unaligned` marks every load as
unaligned, for producers that don't pad their data.

## Layout

| WIT | GC type | flat |
|---|---|---|
| record | `struct` | fields in order, C layout |
| `list<T>` | `(array T)` | `{delta, length}`, elements at address of the pair + `delta` |
| `string` | `(array i8)` | the same, UTF-8 bytes |
| nested record, list or string | `(ref $t)` | stored inline (for a list or string: its pair) |

Alignment follows the canonical ABI: every value, including the first element of a list, is aligned
to its type, and the pair to the index width. Positions are relative to the block, so the block (or
partition) has to start at a multiple of 8. Producers should zero the padding.

A reference to a record is its i32 address. A reference to a list or string is two i32 values, the address
of the elements and the length, as in the canonical ABI. They are read once from the pair, so the block must not
change while it is in use. `descriptor()` reads the two values to call an export.

A function whose only result is a list returns the address, and the length in the exported global `view_len`,
because synth has no multi-value.

Variants, options and v128 are not supported.

## Accepted modules

Views are immutable, non-null and live only in locals, parameters, results and block types.
Rejected with an error: nullable views, views in globals or tables, abstract references (`anyref`),
supertypes, allocation and `*.set`, `ref.test`, `ref.cast`, `ref.eq`, exceptions, SIMD.
Modules with relocations (`--emit-relocs`) are rejected too, because the code offsets change.

A function can still pass a view to an import or return it. The host has to keep the block attached
that long.

## Trust

The pass validates its input and relies on well-formed blocks. Check blocks from untrusted producers
once with `verifyBlock()` and keep them read-only afterwards. Whoever calls an export passes plain
i32 values as the reference, so calls from another component need the same care.

## Files

`gcview.mjs` pass and verifier, `consumer.wat` example, `test.mjs` tests, `synth-test.mjs` the same example
compiled by synth and run in QEMU or on an STM32F429 (`board/`, with `BOARD=1`, this overwrites its firmware), `wat.mjs` a tiny assembler used only by the tests.
