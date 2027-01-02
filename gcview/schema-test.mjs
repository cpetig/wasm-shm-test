// Blocks of any WIT type: a generated guest visits the whole value, once as real GC objects (V8) and once as a view.
// The types are the canonical ones of component-model#773. Started by test.mjs.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { assemble } from './wat.mjs';
import { lower, checkBlock } from './gcview.mjs';
import { parseSchema } from './schema.mjs';
import { attempt, bytes, flat, gcObject, generator, root, run, typed } from './values.mjs';

const { rnd, guest, randomType, randomValue } = generator(3);

// ---- 5. blocks written by flat-types-rust, as the generated code does (writer/), and its verdicts about damaged ones
for (const line of readFileSync(new URL('blocks.txt', import.meta.url), 'utf8').trim().split('\n')) {
  const [name, schema, hex, json, damaged] = line.split(' '), t = typed(bytes(schema)), block = bytes(hex), value = JSON.parse(json), wasm = guest(t);
  const x = run(lower(wasm, { schemas: [t.schema] })), at = 65536 - Math.ceil(block.length / 8) * 8, memory = new Uint8Array(x.blocks.buffer);
  const digest = b => { memory.fill(0xee); memory.set(b, at); return x.digest(...root(t, x.blocks.buffer, at, 4)); };
  assert(checkBlock(t.schema, block), name);
  assert.equal(digest(block), run(wasm).digest(gcObject(t, value)), name);
  let valid = 0; const cases = damaged.split(';');
  for (const c of cases) {
    const [changes, verdict] = c.split(':'), b = block.slice();
    for (const change of changes.split(',')) { const [p, v] = change.split('='); b[p] = +v; }
    assert.equal(checkBlock(t.schema, b), verdict === '1', `${name} ${c}`);
    if (verdict === '1') { digest(b); valid++; }                                      // doesn't trap
  }
  console.log(`flat-types-rust ${name}: equal, ${cases.length} damaged blocks with the same verdict, ${valid} of them valid`);
}

// ---- 6. random types and values
{
  const kinds = {}, count = { types: 0, ambiguous: 0, values: 0, damaged: 0, accepted: 0 };
  while (count.types < 400) {
    const t = typed(Uint8Array.from(randomType(3))), wasm = guest(t), index = [4, 4, 2, 1][rnd(4)], aligned = rnd(3) > 0, options = { index, aligned };
    let x; try { x = run(lower(wasm, { ...options, schemas: [t.schema] })); } catch (e) { assert.match(e.message, /ambiguous/); count.ambiguous++; continue; }
    const real = run(wasm), memory = new Uint8Array(x.blocks.buffer); count.types++;
    JSON.stringify(t.node, (key, v) => { if (v?.kind) kinds[v.kind] = (kinds[v.kind] ?? 0) + 1; return v; });
    for (let k = 0; k < 8; k++) {
      const value = randomValue(t.node), b = flat(t, value, index, aligned); if (!b) continue;
      const at = 65536 - Math.ceil(b.length / 8) * 8, digest = b => { memory.fill(0xee); memory.set(b, at); return attempt(() => x.digest(...root(t, x.blocks.buffer, at, index))); };
      assert(checkBlock(t.schema, b, options)); const want = real.digest(gcObject(t, value)); assert.equal(digest(b), want); count.values++;
      for (let d = 0; d < 10; d++) {
        const c = b.slice(); for (let n = 1 + rnd(2); n--;) c[rnd(c.length)] = rnd(3) ? rnd(16) : rnd(256);
        count.damaged++; if (checkBlock(t.schema, c, options)) { assert.notEqual(digest(c), 'trap'); count.accepted++; }
      }
    }
  }
  console.log(`random types: ${count.types}, ${count.values} values equal, ${count.damaged} damaged blocks, ${count.accepted} accepted and read without a trap (${count.ambiguous} ambiguous types rejected)`);
  assert(count.values > 2500 && Object.keys(kinds).length === 10 && Object.values(kinds).every(n => n > 20), JSON.stringify(kinds));
}

// ---- 7. casts which fail, and types outside of the profile
{
  const V = '(rec (type $v (sub (struct (field i8)))) (type $a (sub final $v (struct (field i8) (field i32)))) (type $b (sub final $v (struct (field i8)))))';
  const fns = `(func (export "cast") (param $v (ref $v)) (result i32) local.get $v ref.cast (ref $a) struct.get $a 1)
    (func (export "test") (param $v (ref $v)) (result i32) local.get $v ref.test (ref $b))
    (func (export "base") (param $v (ref $v)) (result i32) local.get $v ref.test (ref $v) local.get $v ref.cast (ref $v) struct.get_u $v 0 i32.add)
    (func (export "dead") (param $v (ref $v)) (result i32) i32.const 5 return ref.cast (ref $a) ref.test (ref $b))`;
  const g = run(assemble(`(module ${V} ${fns} (func (export "mk") (param i32) (result (ref $v)) local.get 0 if (result (ref $v)) i32.const 1 struct.new $b else i32.const 0 i32.const 42 struct.new $a end))`));
  const x = run(lower(assemble(`(module ${V} ${fns})`))); new DataView(x.blocks.buffer).setUint32(12, 42, true); new Uint8Array(x.blocks.buffer)[16] = 1;
  for (const f of ['cast', 'test', 'base', 'dead']) for (const k of [0, 1]) assert.equal(attempt(() => x[f](k ? 16 : 8)), attempt(() => g[f](g.mk(k))), `${f} ${k}`);

  const L = '(type $f (array f32)) (type $r (struct (field (ref $f))))', list = [0x72, 1, 0x70, 0x76], three = [0x72, 1, 0x67, 0x76, 3];
  const body = `${L} (func (export "n") (param $r (ref $r)) (result i32) local.get $r struct.get $r 0 array.len)`, of = (...s) => run(lower(assemble(`(module ${body})`), { schemas: s.map(x => Uint8Array.from(x)) }));
  assert.equal(of(three).n(0), 3); assert.equal(of(list).n(0), 0);
  assert.throws(() => of(list, three), /ambiguous/);
  for (const [why, wat, re] of [
    ['cast of a record', `(type $r (struct (field i32))) ${V} (func (param (ref $r)) (result i32) local.get 0 ref.test (ref $a))`, /ref\.test/],
    ['subtype of a record', '(type $r (sub (struct (field i32)))) (type $s (sub final $r (struct (field i32) (field i32)))) (func (param (ref $s)))', /subtype/],
    ['variant with two payloads', '(rec (type $v (sub (struct (field i8)))) (type $a (sub final $v (struct (field i8) (field i32) (field i32))))) (func (param (ref $v)))', /subtype/],
    ['mutable payload', '(rec (type $v (sub (struct (field i8)))) (type $a (sub final $v (struct (field i8) (field (mut i32)))))) (func (param (ref $v)))', /mutable/],
  ]) assert.throws(() => lower(assemble(`(module ${wat})`)), re, why);
  for (const s of [[], [0x70], [0x72, 0], [0x7f, 0], [0x67, 0x7f, 0x80, 0], [1]]) assert.throws(() => parseSchema(Uint8Array.from(s)), /schema/);
  console.log('casts and rejections: ok');
}
