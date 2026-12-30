#!/usr/bin/env node
// Lowers GC "view" types to flat data (WebAssembly/component-model#398) in a separate memory.
//
//   node gcview.mjs in.wasm out.wasm [--index 1|2|4] [--unaligned]
//
// A reference becomes the i32 address of flat data in the added memory "blocks":
//   record      fields in order, C layout
//   list/string { delta: IDX, length: IDX }, data at (address of the pair) + delta, unsigned
// Everything is aligned as in the component model's canonical ABI, the pair like its IDX.
// Records and pairs are stored inline in their parent, so reading them only computes an address.
//
// Accepted: read-only, non-null views held in locals, parameters, results and blocks.
// Rejected: everything that could let a view escape or that needs a header (see README.md).
import { readFileSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const fail = m => { throw new Error('gcview: ' + m); };
const uleb = n => { const o = []; do { let b = n % 128; n = Math.floor(n / 128); if (n) b |= 128; o.push(b); } while (n); return o; };
const sleb = v => { const o = []; for (;;) { const b = v & 127; v >>= 7; if ((v === 0 && !(b & 64)) || (v === -1 && b & 64)) { o.push(b); return o; } o.push(b | 128); } };
const I32 = 0x7f;
const SIZE = { 0x78: 1, 0x77: 2, 0x7f: 4, 0x7e: 8, 0x7d: 4, 0x7c: 8 };       // i8 i16 i32 i64 f32 f64
const ABSTRACT_OK = new Set([0x70, 0x6f, 0x73, 0x72]);                        // func extern nofunc noextern

class Reader {
  constructor(b, p = 0, end = b.length) { this.b = b; this.p = p; this.end = end; }
  u8() { return this.p < this.end ? this.b[this.p++] : fail('unexpected end'); }
  u32() { let r = 0, m = 1, b; do { b = this.u8(); r += (b & 127) * m; m *= 128; } while (b & 128); return r; }
  s33() { let r = 0, m = 1, b; do { b = this.u8(); r += (b & 127) * m; m *= 128; } while (b & 128); return b & 64 ? r - m : r; }
  leb() { while (this.u8() & 128); }
  skip(n) { this.p += n; if (this.p > this.end) fail('unexpected end'); }
  raw(from) { return this.b.subarray(from, this.p); }
}

function heapType(r) { const v = r.s33(); return v >= 0 ? { idx: v } : { abs: v + 128 }; }
function storageType(r) {
  const c = r.u8();
  if (c === 0x63 || c === 0x64) return { nullable: c === 0x63, ht: heapType(r) };
  if (c === 0x7b || c in SIZE) return { num: c };
  return { nullable: true, ht: { abs: c }, short: c };
}

function parseTypes(r) {
  const types = [];
  const comp = c => {
    if (c === 0x50 || c === 0x4f) { if (r.u32()) fail('subtypes with a supertype are not supported'); c = r.u8(); }
    const field = () => { const type = storageType(r); return { type, mut: r.u8() === 1 }; };
    const list = f => Array.from({ length: r.u32() }, f);
    if (c === 0x60) return { kind: 'func', params: list(() => storageType(r)), results: list(() => storageType(r)) };
    if (c === 0x5f) return { kind: 'struct', fields: list(field) };
    if (c === 0x5e) return { kind: 'array', elem: field() };
    fail('unknown type form 0x' + c.toString(16));
  };
  for (let n = r.u32(); n--;) { const c = r.u8(); if (c === 0x4e) for (let k = r.u32(); k--;) types.push(comp(r.u8())); else types.push(comp(c)); }
  return types;
}

/** Sizes, alignments and field offsets of the flat representation. */
export function layouts(types, index) {
  const done = types.map(() => null), busy = new Set();
  const item = t => { // representation inside a parent
    if (t.num !== undefined) return t.num in SIZE ? { size: SIZE[t.num], align: SIZE[t.num] } : fail('v128 is not supported');
    if (t.nullable) fail('nullable view reference (use (ref $t))');
    if (t.ht.idx === undefined || types[t.ht.idx].kind === 'func') fail('views may only contain numbers and other views');
    return get(t.ht.idx);
  };
  const get = i => {
    if (done[i]) return done[i];
    const t = types[i];
    if (t.kind === 'array') { done[i] = { size: 2 * index, align: index }; if (t.elem.mut) fail(`type ${i}: mutable array`); const e = item(t.elem.type); return Object.assign(done[i], { stride: e.size, elemAlign: e.align }); }
    if (busy.has(i)) fail(`type ${i}: record contains itself`);
    busy.add(i);
    let size = 0, align = 1; const offsets = [];
    for (const f of t.fields) {
      if (f.mut) fail(`type ${i}: mutable field`);
      const e = item(f.type); size = Math.ceil(size / e.align) * e.align; offsets.push(size); size += e.size; align = Math.max(align, e.align);
    }
    busy.delete(i);
    return done[i] = { size: Math.ceil(size / align) * align, align, offsets };
  };
  types.forEach((t, i) => { if (t.kind !== 'func') get(i); });
  return done;
}

const sections = b => { const r = new Reader(b, 8), out = []; while (r.p < b.length) { const id = r.u8(), n = r.u32(); out.push({ id, body: b.subarray(r.p, r.p + n) }); r.skip(n); } return out; };
export function viewTypes(wasm) { const s = sections(wasm).find(s => s.id === 1); return s ? parseTypes(new Reader(s.body)) : []; }

export function lower(wasm, { index = 4, aligned = true } = {}) {
  if (![1, 2, 4].includes(index)) fail('--index must be 1, 2 or 4');
  if (!WebAssembly.validate(wasm)) fail('input is not a valid module');            // the type safety the lowering relies on
  const secs = sections(wasm), types = viewTypes(wasm), lay = layouts(types, index);
  const isView = t => t.ht?.idx !== undefined && types[t.ht.idx].kind !== 'func';
  const valType = (t, where = '') => {
    if (t.num !== undefined) return [t.num];
    if (isView(t)) { if (t.nullable) fail('nullable view reference (use (ref $t))'); if (where) fail(`view reference stored in a ${where}`); return [I32]; }
    if (t.ht.idx === undefined && !ABSTRACT_OK.has(t.ht.abs)) fail('abstract GC reference (anyref, eqref, ...)');
    return t.short ? [t.short] : [t.nullable ? 0x63 : 0x64, ...(t.ht.idx !== undefined ? sleb(t.ht.idx) : [t.ht.abs])];
  };
  const tableType = r => { const t = valType(storageType(r), 'table'), p = r.p; const f = r.u8(); r.leb(); if (f & 1) r.leb(); return [...t, ...r.raw(p)]; };
  const limits = r => { const f = r.u8(); r.leb(); if (f & 1) r.leb(); if (f & 8) r.leb(); };

  let memories = 0; const funcType = []; let imported = 0;
  for (const s of secs) {
    const r = new Reader(s.body);
    if (s.id === 2) for (let n = r.u32(); n--;) {
      r.skip(r.u32()); r.skip(r.u32()); const k = r.u8();
      if (k === 0) { funcType.push(r.u32()); imported++; } else if (k === 1) tableType(r); else if (k === 2) { limits(r); memories++; } else if (k === 3) { valType(storageType(r), 'global'); r.u8(); } else fail('unsupported import kind ' + k);
    }
    if (s.id === 3) for (let n = r.u32(); n--;) funcType.push(r.u32());
    if (s.id === 5) memories += r.u32();
    if (s.id === 13) fail('exception tags are not supported');
    if (s.id === 0) { const nm = new TextDecoder().decode(s.body.subarray(r.u32() * 0 + r.p, r.p + s.body[0])); if (/^(reloc\.|linking)/.test(nm)) fail(`custom section "${nm}": lowering would invalidate relocations`); }
  }
  const blocks = memories; // index of the added memory

  const load = (op, natural, offset) => { const a = aligned ? Math.log2(natural) : 0; return blocks ? [op, a | 0x40, ...uleb(blocks), ...uleb(offset)] : [op, a, ...uleb(offset)]; };
  const loadIndex = off => load({ 1: 0x2d, 2: 0x2f, 4: 0x28 }[index], index, off);
  const loadItem = (t, sub, off) => { // sub: 2 = plain, 3 = signed, 4 = unsigned
    if (isView(t)) return off ? [0x41, ...sleb(off), 0x6a] : [];
    const op = { 0x7f: 0x28, 0x7e: 0x29, 0x7d: 0x2a, 0x7c: 0x2b, 0x78: sub === 3 ? 0x2c : 0x2d, 0x77: sub === 3 ? 0x2e : 0x2f }[t.num];
    return load(op, SIZE[t.num], off);
  };
  const get = i => [0x20, ...uleb(i)], set = i => [0x21, ...uleb(i)];
  const arrayGet = (ti, sub, ref, idx) => {
    const e = types[ti].elem.type, n = lay[ti].stride, sh = Math.log2(n);
    const scale = n === 1 ? [] : Number.isInteger(sh) ? [0x41, sh, 0x74] : [0x41, ...sleb(n), 0x6c];
    return [...set(idx), ...set(ref),
      ...get(idx), ...get(ref), ...loadIndex(index), 0x4f, 0x04, 0x40, 0x00, 0x0b,     // idx >= length: trap
      ...get(ref), ...get(ref), ...loadIndex(0), 0x6a, ...get(idx), ...scale, 0x6a,    // ref + delta + idx * stride
      ...loadItem(e, sub, 0)];
  };

  // Copies one expression, replacing GC instructions. Returns the new bytes.
  const expr = (r, ref, idx) => {
    const out = []; let depth = 1;
    while (depth) {
      const at = r.p, op = r.u8(); let rep = null;
      if (op === 0x02 || op === 0x03 || op === 0x04) {
        depth++; const c = r.b[r.p];
        if (c === 0x40) r.p++; else if (c === 0x63 || c === 0x64 || (c >= 0x68 && c <= 0x7f)) rep = [op, ...valType(storageType(r))]; else r.leb();
      } else if (op === 0x0b) depth--;
      else if (op === 0x0e) { for (let n = r.u32() + 1; n--;) r.leb(); }
      else if (op === 0x11) { r.leb(); r.leb(); }
      else if ([0x0c, 0x0d, 0x10, 0x12, 0x14, 0x15, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x3f, 0x40, 0x41, 0x42, 0xd2].includes(op)) r.leb();
      else if (op === 0x13) { r.leb(); r.leb(); }
      else if (op === 0x1c) { const n = r.u32(); rep = [op, ...uleb(n)]; for (let k = n; k--;) rep.push(...valType(storageType(r))); }
      else if (op >= 0x28 && op <= 0x3e) { if (r.u32() & 0x40) r.leb(); r.leb(); }
      else if (op === 0x43) r.skip(4);
      else if (op === 0x44) r.skip(8);
      else if (op === 0xd0) { const h = heapType(r); valType({ nullable: true, ht: h }); }
      else if (op === 0xfc) { const s = r.u32(); if (s > 17) fail('unknown instruction 0xfc ' + s); for (let n = [0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 2, 1, 2, 1, 2, 1, 1, 1][s]; n--;) r.leb(); }
      else if (op === 0xfb) {
        const s = r.u32();
        if (s >= 2 && s <= 4) { const t = r.u32(), f = r.u32(); rep = loadItem(types[t].fields[f].type, s, lay[t].offsets[f]); }
        else if (s >= 11 && s <= 13) rep = arrayGet(r.u32(), s - 9, ref, idx);
        else if (s === 15) rep = loadIndex(index);
        else fail(({ 0: 'struct.new', 1: 'struct.new_default', 5: 'struct.set', 6: 'array.new', 7: 'array.new_default', 8: 'array.new_fixed', 9: 'array.new_data', 10: 'array.new_elem', 14: 'array.set', 16: 'array.fill', 17: 'array.copy', 20: 'ref.test', 21: 'ref.test', 22: 'ref.cast', 23: 'ref.cast' }[s] ?? `GC instruction 0xfb ${s}`) + ' is not in the view profile');
      }
      else if (op === 0xd3) fail('ref.eq is not in the view profile');
      else if (!(op <= 0x01 || op === 0x05 || op === 0x0f || op === 0x1a || op === 0x1b || (op >= 0x45 && op <= 0xc4) || op === 0xd1)) fail('unsupported instruction 0x' + op.toString(16));
      for (const b of rep ?? r.raw(at)) out.push(b);
    }
    return out;
  };

  const out = [0, 97, 115, 109, 1, 0, 0, 0];
  const emit = (id, body) => { out.push(id, ...uleb(body.length)); for (const b of body) out.push(b); };
  const vecOf = (r, f) => { const n = r.u32(), o = uleb(n); for (let i = 0; i < n; i++) for (const b of f(i)) o.push(b); return o; };
  const extra = { 5: [0, 1], 7: [6, ...new TextEncoder().encode('blocks'), 2, ...uleb(blocks)] }; // (memory (export "blocks") 1)
  const append = (id, s) => { const r = s ? new Reader(s.body) : null, n = r ? r.u32() : 0; emit(id, [...uleb(n + 1), ...(r ? s.body.subarray(r.p) : []), ...extra[id]]); delete extra[id]; };
  const ORDER = [1, 2, 3, 4, 5, 13, 6, 7, 8, 9, 12, 10, 11], rank = id => ORDER.indexOf(id);
  for (const s of secs) {
    const r = new Reader(s.body);
    if (s.id) for (const id of [5, 7]) if (extra[id] && rank(s.id) > rank(id)) append(id);
    if (s.id === 1) emit(1, [...uleb(types.length), ...types.flatMap(t => t.kind === 'func' // view types become unused () -> () so indices stay valid
      ? [0x60, ...uleb(t.params.length), ...t.params.flatMap(x => valType(x)), ...uleb(t.results.length), ...t.results.flatMap(x => valType(x))] : [0x60, 0, 0])]);
    else if (s.id === 4) { if (s.body.includes(0x63) || s.body.includes(0x64)) { const q = new Reader(s.body); for (let n = q.u32(); n--;) { if (q.b[q.p] === 0x40) fail('tables with initialisers are not supported'); tableType(q); } } emit(4, s.body); }
    else if (s.id === 5 || s.id === 7) append(s.id, s);
    else if (s.id === 6) emit(6, vecOf(r, () => { const t = valType(storageType(r), 'global'), m = r.u8(); return [...t, m, ...expr(r)]; }));
    else if (s.id === 10) emit(10, vecOf(r, i => {
      r.u32(); let n = types[funcType[imported + i]].params.length; const groups = r.u32(), decl = [];
      for (let g = groups; g--;) { const c = r.u32(); n += c; decl.push(...uleb(c), ...valType(storageType(r))); }
      const code = expr(r, n, n + 1), body = [...uleb(groups + 1), ...decl, 2, I32, ...code];
      return [...uleb(body.length), ...body];
    }));
    else emit(s.id, s.body);
  }
  for (const id of [5, 7]) if (extra[id]) append(id);
  const result = new Uint8Array(out);
  if (!WebAssembly.validate(result)) fail('internal error: output does not validate');
  return result;
}

/** Checks a block written by an untrusted producer. The block must stay read-only afterwards.
 *  Alignment is checked relative to the block, so the block itself must start at a multiple of 8. */
export function verifyBlock(types, typeIndex, bytes, root = 0, index = 4, aligned = true) {
  const lay = layouts(types, index), dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const rd = p => index === 1 ? dv.getUint8(p) : index === 2 ? dv.getUint16(p, true) : dv.getUint32(p, true);
  let budget = 4 * bytes.length + 16; // bounds the work if many headers share the same data
  const visit = (i, p) => {
    if (--budget < 0 || p + lay[i].size > bytes.length || (aligned && p % lay[i].align)) return false;
    const t = types[i];
    if (t.kind === 'struct') return t.fields.every((f, k) => f.type.num !== undefined || visit(f.type.ht.idx, p + lay[i].offsets[k]));
    const start = p + rd(p), n = rd(p + index), step = lay[i].stride;
    if (start + n * step > bytes.length || (aligned && n && start % lay[i].elemAlign)) return false;
    if (t.elem.type.num === undefined) for (let k = 0; k < n; k++) if (!visit(t.elem.type.ht.idx, start + k * step)) return false;
    return true;
  };
  return visit(typeIndex, root);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const a = process.argv.slice(2), at = a.indexOf('--index'), index = at < 0 ? 4 : +a.splice(at, 2)[1], aligned = !a.includes('--unaligned');
  const [src, dst] = a.filter(x => !x.startsWith('--'));
  if (!dst) { console.error('usage: gcview.mjs in.wasm out.wasm [--index 1|2|4] [--unaligned]'); process.exit(2); }
  try { const o = lower(readFileSync(src), { index, aligned }); writeFileSync(dst, o); console.log(`${dst}: ${o.length} bytes`); } catch (e) { console.error(e.message); process.exit(1); }
}
