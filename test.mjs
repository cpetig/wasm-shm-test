// node test.mjs : compares consumer.wat on V8's real GC with the lowered module on flat blocks.
import { readFileSync, writeFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { assemble } from './wat.mjs';
import { lower, viewTypes, layouts, verifyBlock } from './gcview.mjs';

const wat = readFileSync(new URL('consumer.wat', import.meta.url), 'utf8');
const gc = assemble(wat), types = viewTypes(gc), READINGS = 3;
const TYPES = wat.slice(wat.indexOf('(type $string'), wat.indexOf('(memory 1)'));
writeFileSync(new URL('consumer.wasm', import.meta.url), gc);
const run = b => new WebAssembly.Instance(new WebAssembly.Module(b)).exports;
let seed = 1; const rnd = n => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);

// ---- the same value as a real GC object and as a flat block
const num = { 0x78: 'i32', 0x77: 'i32', 0x7f: 'i32', 0x7e: 'i64', 0x7d: 'f32' };
const NAMES = ['$string', '$u16s', '$reading', '$readings'];
function gcObject(value) {
  const c = []; const go = (t, v) => {
    if (t.num !== undefined) return c.push(`${num[t.num]}.const ${v}`);
    const d = types[t.ht.idx], n = NAMES[t.ht.idx];
    if (d.kind === 'struct') { d.fields.forEach((f, i) => go(f.type, v[i])); c.push(`struct.new ${n}`); }
    else { v.forEach(x => go(d.elem.type, x)); c.push(`array.new_fixed ${n} ${v.length}`); }
  };
  go({ ht: { idx: READINGS } }, value);
  return run(assemble(`(module ${TYPES} (func (export "root") (result (ref $readings)) ${c.join(' ')}))`)).root();
}
// Same order as flat-types-rust: root first, entries allocated before their contents. pad=false: no alignment, like the crate.
// Padding stays zero, so that it can't leak old memory contents.
function flat(value, index, pad) {
  const lay = layouts(types, index), buf = new Uint8Array(1 << 16), dv = new DataView(buf.buffer); let end = lay[READINGS].size;
  const wr = (p, v) => { assert(v < 2 ** (8 * index), 'index overflow'); index === 1 ? dv.setUint8(p, v) : index === 2 ? dv.setUint16(p, v, true) : dv.setUint32(p, v, true); };
  const go = (t, v, p) => {
    switch (t.num) { case 0x78: return dv.setUint8(p, v); case 0x77: return dv.setUint16(p, v, true); case 0x7f: return dv.setUint32(p, v, true); case 0x7e: return dv.setBigUint64(p, BigInt(v), true); case 0x7d: return dv.setFloat32(p, v, true); }
    const i = t.ht.idx, d = types[i];
    if (d.kind === 'struct') return d.fields.forEach((f, k) => go(f.type, v[k], p + lay[i].offsets[k]));
    if (pad) end = Math.ceil(end / lay[i].elemAlign) * lay[i].elemAlign;
    const at = end; wr(p, at - p); wr(p + index, v.length); end += v.length * lay[i].stride;
    v.forEach((x, k) => go(d.elem.type, x, at + k * lay[i].stride));
  };
  go({ ht: { idx: READINGS } }, value, 0);
  return buf.slice(0, end);
}
const reading = small => [Array.from({ length: rnd(small ? 4 : 12) }, () => rnd(128)), rnd(1 << 24) * 1000003, rnd(20000) / 8 - 1000, rnd(2), Array.from({ length: rnd(small ? 3 : 20) }, () => rnd(65536))];
const attempt = f => { try { return f(); } catch (e) { if (e instanceof WebAssembly.RuntimeError) return 'trap'; throw e; } };
function calls(x, root, v) {
  const o = [x.count(root), x.sum_samples(root), x.hottest(root)];
  for (let i = 0; i <= v.length; i++) { // the last index is out of bounds
    o.push(attempt(() => x.name_len(root, i)), attempt(() => x.time(root, i)), attempt(() => x.door(root, i)));
    for (let j = 0; j <= (v[i]?.[0].length ?? 0); j++) o.push(attempt(() => x.name_byte(root, i, j)));
  }
  o.push(attempt(() => x.name_len(root, -1))); return o;
}

// ---- 1. differential test
const real = run(gc); let compared = 0, traps = 0, cases = 0, misaligned = 0;
for (const index of [1, 2, 4]) for (const pad of [false, true]) { const aligned = pad;
  const x = run(lower(gc, { index, aligned })), mem = new Uint8Array(x.blocks.buffer);
  for (let n = 0; n < 100; n++) {
    const v = Array.from({ length: rnd(index === 1 ? 4 : 9) }, () => reading(index === 1)), b = flat(v, index, pad);
    assert(verifyBlock(types, READINGS, b, 0, index, pad)); if (!pad && !verifyBlock(types, READINGS, b, 0, index)) misaligned++;
    const at = Math.floor((65536 - b.length) / 8) * 8; mem.fill(0xee); mem.set(b, at);
    const want = calls(real, gcObject(v), v), got = calls(x, at, v);
    assert.deepEqual(got, want); compared += got.length; traps += got.filter(r => r === 'trap').length; cases++;
  }
}
console.log(`differential: ${cases} values, ${compared} results equal, ${traps} of them traps`);
assert(misaligned > 0); console.log(`alignment: ${misaligned} of 300 unpadded blocks rejected by the verifier, all padded ones accepted`);

// ---- 2. the Vec<String> buffer from flat-types-rust's own test (u8 index, header at address 2)
{
  const m = assemble(`(module (type $s (array i8)) (type $l (array (ref $s)))
    (func (export "n") (param $l (ref $l)) (result i32) local.get $l array.len)
    (func (export "len") (param $l (ref $l)) (param $i i32) (result i32) local.get $l local.get $i array.get $l array.len)
    (func (export "at") (param $l (ref $l)) (param $i i32) (param $j i32) (result i32) local.get $l local.get $i array.get $l local.get $j array.get_u $s))`);
  const x = run(lower(m, { index: 1 })), b = [0, 0, 4, 3, 0, 0, 6, 1, 5, 1, 4, 2, 65, 66, 67, 67];
  new Uint8Array(x.blocks.buffer).set(b);
  const s = Array.from({ length: x.n(2) }, (_, i) => String.fromCharCode(...Array.from({ length: x.len(2, i) }, (_, j) => x.at(2, i, j))));
  assert.deepEqual(s, ['A', 'B', 'CC']); console.log('flat-types-rust buffer:', s.join(' '));
}

// ---- 2b. byte dumps from "Allocation pools & Shared memory in WIT" (Petig, September 2024), slides 5 to 7
{
  const hex = h => h.match(/[0-9a-f]{2}/g).map(b => parseInt(b, 16));
  const T = '(type $s (array i8)) (type $l (array (ref $s))) (type $ll (array (ref $l)))';
  const flatList = assemble(`(module ${T} (type $d (struct (field i32) (field (ref $l))))
    (func (export "id") (param $d (ref $d)) (result i32) local.get $d struct.get $d 0)
    (func (export "n") (param $d (ref $d)) (result i32) local.get $d struct.get $d 1 array.len)
    (func (export "len") (param $d (ref $d)) (param $i i32) (result i32) local.get $d struct.get $d 1 local.get $i array.get $l array.len)
    (func (export "at") (param $d (ref $d)) (param $i i32) (param $j i32) (result i32) local.get $d struct.get $d 1 local.get $i array.get $l local.get $j array.get_u $s))`);
  const nested = assemble(`(module ${T} (type $d (struct (field i32) (field (ref $ll))))
    (func $sub (export "sub") (param $d (ref $d)) (param $k i32) (result (ref $l)) local.get $d struct.get $d 1 local.get $k array.get $ll)
    (func (export "id") (param $d (ref $d)) (result i32) local.get $d struct.get $d 0)
    (func (export "m") (param $d (ref $d)) (result i32) local.get $d struct.get $d 1 array.len)
    (func (export "n") (param $l (ref $l)) (result i32) local.get $l array.len)
    (func (export "len") (param $l (ref $l)) (param $i i32) (result i32) local.get $l local.get $i array.get $l array.len)
    (func (export "at") (param $l (ref $l)) (param $i i32) (param $j i32) (result i32) local.get $l local.get $i array.get $l local.get $j array.get_u $s))`);
  const strings = (x, r) => Array.from({ length: x.n(r) }, (_, i) => String.fromCharCode(...Array.from({ length: x.len(r, i) }, (_, j) => x.at(r, i, j))));
  const at = 264; // any address works, the data is position independent
  const check = (name, m, index, h, want) => {
    const x = run(lower(m, { index })), b = new Uint8Array(hex(h)), t = viewTypes(m);
    assert(verifyBlock(t, t.findIndex(d => d.kind === 'struct'), b, 0, index), name);
    new Uint8Array(x.blocks.buffer).set(b, at); assert.equal(x.id(at), 0x12345678);
    const got = x.m ? Array.from({ length: x.m(at) }, (_, k) => strings(x, x.sub(at, k))) : strings(x, at);
    assert.deepEqual(got, want); console.log(`${name}:`, JSON.stringify(got));
  };
  check('slide 5, 16 bit', flatList, 2, '78563412 0400 0200 0800 0600 0a00 0400 737472696e67 64617461', ['string', 'data']);
  check('slide 6, 8 bit', flatList, 1, '78563412 0202 0406 0804 737472696e67 64617461', ['string', 'data']);
  check('slide 7, nested', nested, 1, '78563412 0202 0402 1001 0406 0804 737472696e67 64617461 0204 74657374', [['string', 'data'], ['test']]);
}

// ---- 3. corrupted blocks: whatever the verifier accepts must never read past the block
{
  const x = run(lower(gc)), mem = new Uint8Array(x.blocks.buffer); let rejected = 0, accepted = 0;
  for (let n = 0; n < 3000; n++) {
    const v = Array.from({ length: 1 + rnd(4) }, () => reading(true)), raw = flat(v, 4, true), b = new Uint8Array(Math.ceil(raw.length / 8) * 8); b.set(raw);
    for (let k = 1 + rnd(3); k--;) b[rnd(b.length)] = rnd(4) ? rnd(32) : rnd(256);
    if (!verifyBlock(types, READINGS, b)) { rejected++; continue; }
    accepted++; const at = 65536 - b.length; mem.set(b, at);              // ends exactly at the end of memory
    const c = x.count(at); x.sum_samples(at); x.hottest(at);
    for (let i = 0; i < c; i++) { x.time(at, i); const l = x.name_len(at, i); for (let j = 0; j < l; j++) x.name_byte(at, i, j); }
  }
  console.log(`corrupted blocks: ${rejected} rejected, ${accepted} accepted and read without a trap`);
}

// ---- 4. modules outside the profile
const P = '(type $s (array i8)) (type $r (struct (field i32)))';
for (const [why, body, re] of [
  ['allocation', `${P} (func (result (ref $r)) i32.const 1 struct.new $r)`, /struct\.new/],
  ['nullable view', `${P} (func (param (ref null $s)))`, /nullable/],
  ['view in a global', `${P} (global $g (mut (ref null $s)) (ref.null $s))`, /nullable|global/],
  ['ref.test', `${P} (func (param (ref $r)) (result i32) local.get 0 ref.test (ref $r))`, /ref\.test/],
  ['anyref', `${P} (func (param (ref $r)) (result anyref) local.get 0)`, /abstract/],
  ['ref.eq', `${P} (func (param (ref $r)) (result i32) local.get 0 local.get 0 ref.eq)`, /ref\.eq/],
  ['mutable field', `(type $m (struct (field (mut i32)))) (func (param (ref $m)))`, /mutable/],
  ['invalid module', `${P} (func (result i32))`, /not a valid/],
]) assert.throws(() => lower(assemble(`(module ${body})`)), re, why);
console.log('rejections: ok');
const low = lower(gc); writeFileSync(new URL('consumer.lowered.wasm', import.meta.url), low);
console.log(`sizes: ${gc.length} bytes with GC, ${low.length} lowered`);
