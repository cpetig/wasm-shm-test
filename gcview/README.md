# gcview: GC instructions as a view on flat shared memory

`gcview.mjs` rewrites a core module that reads its data through standard Wasm GC instructions into
one that reads flat data (component-model#398, layout of `flat-types-rust`) from a separate memory,
exported as `blocks`. The output has no GC types or instructions, but does need multi-memory if the
module already has a memory.

    node test.mjs                                          # all tests, needs Node 22+
    node gcview.mjs in.wasm out.wasm [--index 1|2|4] [--unaligned] [--schema <hex>]..

The GC types are the canonical ones of the `gc` option proposed in
[component-model#773](https://github.com/WebAssembly/component-model/pull/773) (at `e2eac9d`). So a guest written for this ABI can read a
block without a copy. How this fits to the rules for blocks and leases is described in
[DESIGN.md](../DESIGN.md#languages-with-a-garbage-collector).

`--index` is the width of `delta` and `length` (default 4). `--unaligned` marks every load as
unaligned, for producers that don't pad their data. `--schema` is the WIT type of a block, in the format of the module `schema` of
`flat-types-rust`. It is only necessary for lists with a fixed length, once for each type of block the module reads.

## Layout

| WIT | GC type | flat |
|---|---|---|
| record | `struct` | fields in order, C layout |
| `list<T>` | `(array T)` | `{delta, length}`, elements at address of the pair + `delta` |
| `string` | `(array i8)` | the same, UTF-8 bytes |
| `variant`, `option`, `result` | `rec` group: an open `struct` with the discriminant, a final subtype for each case | discriminant, and the payload at the same position for all cases |
| `list<T, N>` | `(array T)` | N elements |
| `bool`, `enum`, `flags`, `char` | `i8`, `i16` or `i32` | the same size |
| nested record, variant, list or string | `(ref $t)` | stored inline (for a list or string: its pair) |

Alignment follows the canonical ABI: every value, including the first element of a list, is aligned
to its type, and the pair to the index width. Positions are relative to the block, so the block (or
partition) has to start at a multiple of 8. Producers should zero the padding.

A reference to a record or variant is its i32 address. `ref.test`, `ref.cast`, `br_on_cast` and `br_on_cast_fail` to a case of a variant
compare the discriminant. A reference to a list or string is two i32 values, the address
of the elements and the length, as in the canonical ABI. They are read once from the pair, so the block must not
change while it is in use. `descriptor()` reads the two values to call an export.

A function whose only result is a list returns the address, and the length in the exported global `view_len`,
because synth has no multi-value.

`list<T>` and `list<T, N>` have the same GC type, so only the schema tells where the elements are. If a module needs both layouts for the
same type of a record or list it is rejected as ambiguous. A function returning a `list<T, N>` returns any length, so the caller has to check that it is N. Lists with a maximum length (`list<T, ..N>`) and v128 are not supported.

## Accepted modules

Views are immutable, non-null and live only in locals, parameters, results and block types.
Rejected with an error: nullable views, views in globals or tables, abstract references (`anyref`),
supertypes and casts except for variants, allocation and `*.set`, `ref.eq`, exceptions, SIMD.
Functions with views in their signature can only be called directly, so no `ref.func`, `call_ref` or `call_indirect` for them, and they can't be in a table: `call_indirect` compares
the types at run time, where a view is just an `i32`. For the same reason a module using `call_indirect` can't have function types in a `rec` group or with subtypes.
This includes every module with mutable objects of its own, so usual compilers for GC languages need a copy instead.
Modules with relocations (`--emit-relocs`) are rejected too, because the code offsets change.

The memories of the module can have 64 bit addresses, the added one always has 32 bit.

A function can still pass a view to an import or return it. The host has to keep the block attached
that long.

## Trust

The pass validates its input and relies on well-formed blocks. Check blocks from untrusted producers
once with `checkBlock()` and keep them read-only afterwards, this is what a lease guarantees. It needs the schema, and follows the same rules as
`detach-checked` of the host. `verifyBlock()` only knows the GC types, so it can't check `bool`, `char`, UTF-8 and discriminants. Whoever calls an export passes plain
i32 values as the reference, so calls from another component need the same care.

**Linking:** the types of imports and exports don't show views any more, `(ref $r)` and `i32` have become the same. Whoever connects modules, also those inside of one component,
has to compare their types *before* the pass. Otherwise a second module could pass any number as a reference.

The module itself can be hostile. `hostile-test.mjs` contains known attacks, and changes a valid guest at random: each result has to be rejected, or to behave as with real GC
objects (V8), whatever is around the block and wherever it is. This tests the pass, not the compiler behind it. `node hostile-test.mjs 60` tries this for a minute, `SEED=n` uses other changes.

## Files

`gcview.mjs` pass and verifier, `schema.mjs` GC types of a WIT type, `consumer.wat` example, `test.mjs`, `schema-test.mjs` and `hostile-test.mjs` tests, `blocks.txt`
blocks and verdicts of `flat-types-rust` for them (written by `writer/`: `cargo run > ../blocks.txt`), `synth-test.mjs` this example,
`variants.wat` and guests for random types, compiled by synth and run in QEMU or on an STM32F429 (`board/`, with `BOARD=1`, this overwrites its firmware),
`values.mjs` and `wat.mjs` random values and a tiny assembler, used only by the tests.
