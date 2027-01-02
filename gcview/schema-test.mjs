// Blocks of any WIT type: a generated guest visits the whole value, once as real GC objects (V8) and once as a view.
// The types are the canonical ones of component-model#773. Started by test.mjs.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import { assemble } from './wat.mjs';
import { lower, layouts, checkBlock } from './gcview.mjs';
import { gcTypes, parseSchema, typesToWat } from './schema.mjs';

const bytes = hex => Uint8Array.from(hex.match(/../g) ?? [], b => parseInt(b, 16));
const run = b => new WebAssembly.Instance(new WebAssembly.Module(b)).exports;
const attempt = f => { try { return f(); } catch (e) { if (e instanceof WebAssembly.RuntimeError) return 'trap'; throw e; } };
let seed = 3; const rnd = n => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);
const VALUE = { 0x78: 'i32', 0x77: 'i32', 0x7f: 'i32', 0x7e: 'i64', 0x7d: 'f32', 0x7c: 'f64' };
const typed = schema => { const node = parseSchema(schema), types = gcTypes([node]); return { schema, node, types }; };

// ---- a guest with the function `digest`, which depends on each part of the value. All ways to look at a variant are in use.
const mix = x => `local.get $h i32.const 31 i32.mul ${x} i32.add local.set $h`;
function guest({ node, types }) {
  const funcs = [];
  const def = (type, body, locals = '') => { funcs.push(`(func $d${funcs.length} (param $h i32) (param $v ${type}) (result i32) ${locals} ${body} local.get $h)`); return `call $d${funcs.length - 1}`; };
  const read = (op, n) => n.num === 0x78 || n.num === 0x77 ? op + (n.signed ? '_s' : '_u') : op;
  const visit = n => { // [h, value] -> [h]
    const ref = `(ref $t${n.gc})`;
    if (n.num !== undefined) return def(VALUE[n.num], { i32: mix('local.get $v'), f32: mix('local.get $v i32.reinterpret_f32') }[VALUE[n.num]]
      ?? ['', 'i64.const 32 i64.shr_u'].map(s => mix(`local.get $v ${n.num === 0x7c ? 'i64.reinterpret_f64' : ''} ${s} i32.wrap_i64`)).join(' '));
    if (n.kind === 'record') { const f = n.fields.map(visit); return def(ref, n.fields.map((x, i) => `local.get $h local.get $v ${read('struct.get', x)} $t${n.gc} ${i} ${f[i]} local.set $h`).join('\n')); }
    if (n.kind === 'variant') {
      const f = n.cases.map(c => c && visit(c)), type = i => `$t${n.gc + 1 + i}`, style = rnd(4), all = n.cases.map((_, i) => i);
      const found = (i, value) => `${mix(`i32.const ${i}`)} ${f[i] ? `local.get $h ${value} ${read('struct.get', n.cases[i])} ${type(i)} 1 ${f[i]} local.set $h` : ''} local.get $h return`;
      const cast = i => found(i, `local.get $v ref.cast (ref ${type(i)})`), known = i => `local.set $c${i} ${found(i, `local.get $c${i}`)}`, base = `(ref $t${n.gc})`;
      const body = [
        () => `block $none ${all.map(i => `block $k${i}`).reverse().join(' ')} local.get $v struct.get_u $t${n.gc} 0 br_table ${all.map(i => `$k${i}`).join(' ')} $none ${all.map(i => `end ${cast(i)}`).join('\n')} end`,
        () => all.map(i => `local.get $v ref.test (ref ${type(i)}) if ${cast(i)} end`).join('\n'),
        () => all.map(i => `block $next block $hit (result (ref ${type(i)})) local.get $v br_on_cast $hit ${base} (ref ${type(i)}) drop br $next end ${known(i)} end`).join('\n'),
        () => all.map(i => `block $miss (result ${base}) local.get $v br_on_cast_fail $miss ${base} (ref ${type(i)}) ${known(i)} end drop`).join('\n'),
      ][style]();
      return def(ref, body + ' unreachable', all.map(i => `(local $c${i} (ref ${type(i)}))`).join(' '));
    }
    const e = n.kind === 'string' ? { num: 0x78 } : n.element, f = visit(e);
    return def(ref, `${mix('local.get $v array.len')} block $done loop $next local.get $i local.get $v array.len i32.ge_u br_if $done
      local.get $h local.get $v local.get $i ${read('array.get', e)} $t${n.gc} ${f} local.set $h
      local.get $i i32.const 1 i32.add local.set $i br $next end end`, '(local $i i32)');
  };
  const root = visit(node);
  return assemble(`(module ${typesToWat(types)} ${funcs.join('\n')} (func (export "digest") (param $v (ref $t${node.gc})) (result i32) i32.const 7 local.get $v ${root}))`);
}

// ---- the same value as GC objects and as a block
function gcObject({ node, types }, value) {
  const c = [];
  const go = (n, v) => {
    if (n.num !== undefined) c.push(`${VALUE[n.num]}.const ${v}`);
    else if (n.kind === 'record') { n.fields.forEach((f, i) => go(f, v[i])); c.push(`struct.new $t${n.gc}`); }
    else if (n.kind === 'variant') { c.push(`i32.const ${v[0]}`); if (n.cases[v[0]]) go(n.cases[v[0]], v[1]); c.push(`struct.new $t${n.gc + 1 + v[0]}`); }
    else { v.forEach(x => go(n.element ?? { num: 0x78 }, x)); c.push(`array.new_fixed $t${n.gc} ${v.length}`); }
  };
  go(node, value);
  return run(assemble(`(module ${typesToWat(types)} (func (export "root") (result (ref $t${node.gc})) ${c.join(' ')}))`)).root();
}
function flat({ node, types, schema }, value, index, pad) { // null: an offset doesn't fit
  const lay = layouts(types, index, [schema]), buf = new Uint8Array(1 << 16), dv = new DataView(buf.buffer); let fits = true;
  const SIZE = { 0x78: 1, 0x77: 2, 0x7f: 4, 0x7e: 8, 0x7d: 4, 0x7c: 8 }, size = n => n.num !== undefined ? SIZE[n.num] : n.count ? n.count * lay[n.gc].stride : lay[n.gc].size;
  const int = (p, size, v) => size === 1 ? dv.setUint8(p, v) : size === 2 ? dv.setUint16(p, v, true) : dv.setUint32(p, v, true);
  let end = size(node);
  const go = (n, v, p) => {
    if (n.num === 0x7e) dv.setBigInt64(p, BigInt(v), true); else if (n.num === 0x7d) dv.setFloat32(p, v, true); else if (n.num === 0x7c) dv.setFloat64(p, v, true);
    else if (n.num !== undefined) int(p, SIZE[n.num], v);
    else if (n.kind === 'record') n.fields.forEach((f, i) => go(f, v[i], p + lay[n.gc].offsets[i]));
    else if (n.kind === 'variant') { int(p, lay[n.gc].variant.tag, v[0]); if (n.cases[v[0]]) go(n.cases[v[0]], v[1], p + lay[n.gc].offsets[1]); }
    else {
      const l = lay[n.gc]; let at = p;
      if (n.kind !== 'array') { if (pad) end = Math.ceil(end / l.elemAlign) * l.elemAlign; at = end; fits &&= at - p < 2 ** (8 * index) && v.length < 2 ** (8 * index); int(p, index, at - p); int(p + index, index, v.length); end += v.length * l.stride; }
      v.forEach((x, k) => go(n.element ?? { num: 0x78 }, x, at + k * l.stride));
    }
  };
  go(node, value, 0); return fits ? buf.slice(0, end) : null;
}
const root = ({ node }, memory, at, index) => { // what the host passes to the export
  const dv = new DataView(memory), rd = p => index === 1 ? dv.getUint8(p) : index === 2 ? dv.getUint16(p, true) : dv.getUint32(p, true);
  return node.kind === 'array' ? [at, node.count] : node.kind === 'list' || node.kind === 'string' ? [at + rd(at), rd(at + index)] : [at];
};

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
const SCALARS = [0x7f, 0x7e, 0x7d, 0x7c, 0x7b, 0x7a, 0x79, 0x78, 0x77, 0x76, 0x75, 0x74];
const times = (n, f) => Array.from({ length: n }, f).flat();
function randomType(depth, nested = false) {
  const k = rnd(depth ? 12 : 4) + (nested || depth === 0 ? 0 : 4), sub = () => randomType(Math.max(0, depth - 1), true), optional = () => rnd(3) ? [1, ...sub()] : [0];
  if (k < 2) return [SCALARS[rnd(SCALARS.length)]];
  if (k === 2) return rnd(2) ? [0x6e, 1 + rnd(32)] : rnd(4) ? [0x6d, 1 + rnd(9)] : [0x6d, 0xac, 2];
  if (k === 3) return [0x73];
  if (k < 6) return [0x72, ...(n => [n, ...times(n, sub)])(1 + rnd(4))];
  if (k < 8) return [0x70, ...sub()];
  if (k === 8) return [0x67, ...sub(), 1 + rnd(3)];
  if (k === 9) return [0x6b, ...sub()];
  if (k === 10) return [0x6a, ...optional(), ...optional()];
  if (k > 11) return [0x72, 1, ...sub()];
  return [0x71, ...(n => [n, ...times(n, optional)])(1 + rnd(5))];
}
function randomValue(n) {
  switch (n.kind) {
    case 'bool': return rnd(2);
    case 'char': return [65, 0x20ac, 0x10ffff, 0xd7ff, 0xe000][rnd(5)];
    case 'enum': case 'flags': return rnd(2 ** 24) % (n.max + 1);
    case 'number': return n.num >= 0x7e ? rnd(2 ** 24) - 2 ** 23 : n.num >= 0x7c ? rnd(1e6) / 8 - 5e4 : n.num === 0x77 ? rnd(65536) - (n.signed ? 32768 : 0) : rnd(256) - (n.signed ? 128 : 0);
    case 'string': return [...new TextEncoder().encode(times(rnd(5), () => ['a', 'ß', '€', '𝄞'][rnd(4)]).join(''))];
    case 'record': return n.fields.map(randomValue);
    case 'variant': { const k = rnd(n.cases.length); return n.cases[k] ? [k, randomValue(n.cases[k])] : [k]; }
    default: return Array.from({ length: n.count ?? rnd(4) }, () => randomValue(n.element));
  }
}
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
