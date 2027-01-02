#!/usr/bin/env node
// Lowers GC "view" types to flat data (WebAssembly/component-model#398) in a separate memory.
//
//   node gcview.mjs in.wasm out.wasm [--index 1|2|4] [--unaligned] [--schema <hex>]..
//
// Flat data in the added memory "blocks":
//   record      fields in order, C layout
//   list/string { delta: IDX, length: IDX }, data at (address of the pair) + delta, unsigned
// A reference to a record becomes its i32 address, one to an array two i32: address of the elements and length,
// as in the canonical ABI. They are read from the pair once, by the instruction which reads the field or element.
//   list<T, N>  the elements, in place
//   variant     discriminant, payload at the same position for all cases
// A reference to a variant is its address as well. Casting it to one of the cases compares the discriminant.
// Everything is aligned as in the component model's canonical ABI, the pair like its IDX.
// Records and pairs are stored inline in their parent, so reading a record only computes an address.
//
// Accepted: read-only, non-null views held in locals, parameters, results and blocks.
// Rejected: everything that could let a view escape or that needs a header (see README.md).
// The module can be hostile. What the input has proven by its types still holds afterwards, but a check at run time can't tell
// a view from an integer any more. So nothing with views may depend on one: functions with views are only called directly.
import { readFileSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { gcTypes, parseSchema } from './schema.mjs';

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
  const types = [], list = f => Array.from({ length: r.u32() }, f);
  const comp = (start, members) => {
    let c = r.u8(), supers = [], final = true;
    if (c === 0x50 || c === 0x4f) { final = c === 0x4f; supers = list(() => r.u32()); c = r.u8(); }
    const field = () => { const type = storageType(r); return { type, mut: r.u8() === 1 }; }, common = { final, supers, start, members };
    if (c === 0x60) return { kind: 'func', params: list(() => storageType(r)), results: list(() => storageType(r)), ...common };
    if (c === 0x5f) return { kind: 'struct', fields: list(field), ...common };
    if (c === 0x5e) return { kind: 'array', elem: field(), ...common };
    fail('unknown type form 0x' + c.toString(16));
  };
  for (let n = r.u32(); n--;) {
    const start = types.length; let members = 1;
    if (r.b[r.p] === 0x4e) { r.u8(); members = r.u32(); }
    for (let k = members; k--;) types.push(comp(start, members));
  }
  return types;
}

/** Equal types get the same number, even if they are declared more than once. */
function canonical(types) {
  const ids = new Map(), out = [];
  const number = key => { if (!ids.has(key)) ids.set(key, ids.size); return ids.get(key); };
  for (let i = 0; i < types.length; i += types[i].members) {
    const index = k => k >= i ? 'rec' + (k - i) : out[k];
    const type = t => t.num ?? [t.nullable, t.ht.idx === undefined ? 'abs' + t.ht.abs : index(t.ht.idx)], field = f => [type(f.type), f.mut];
    const group = JSON.stringify(types.slice(i, i + types[i].members).map(t => [t.kind, t.final, t.supers.map(index),
      t.kind === 'func' ? [t.params.map(type), t.results.map(type)] : t.kind === 'array' ? field(t.elem) : t.fields.map(field)]));
    for (let k = 0; k < types[i].members; k++) out.push(number(k + group));
  }
  return out;
}

// A variant is a rec group: an open struct with just the discriminant, and a final subtype for each case, which can have a payload
function isVariant(types, i) {
  const [base, ...cases] = types.slice(i, i + types[i].members), TAG = [0x78, 0x77, 0x7f];
  const starts = t => t.kind === 'struct' && TAG.includes(t.fields[0]?.type.num) && !t.fields[0].mut && t.fields[0].type.num === base.fields[0].type.num;
  return cases.length > 0 && base.kind === 'struct' && starts(base) && base.fields.length === 1 && !base.final && !base.supers.length
    && cases.every(c => starts(c) && c.final && c.supers.length === 1 && c.supers[0] === i && c.fields.length <= 2);
}

/** Sizes, alignments and field offsets of the flat representation. `schemas` are the WIT types of all blocks,
 *  only needed for lists with a fixed length: these have the same GC type as other lists. */
export function layouts(types, index, schemas = []) {
  const wit = gcTypes(schemas.map(s => parseSchema(s))), shift = types.length;
  const move = t => t.num !== undefined ? t : { ...t, ht: { idx: t.ht.idx + shift } };
  const all = [...types, ...wit.map(t => ({ ...t, start: t.start + shift, supers: t.supers.map(s => s + shift), fields: t.fields?.map(f => ({ ...f, type: move(f.type) })), elem: t.elem && { ...t.elem, type: move(t.elem.type) } }))];
  const ids = canonical(all), inline = new Map();
  for (let i = shift; i < all.length; i++) inline.has(ids[i]) ? inline.get(ids[i]).add(all[i].inline.join()) : inline.set(ids[i], new Set([all[i].inline.join()]));
  const counts = i => {
    const known = [...inline.get(ids[i]) ?? []];
    if (known.length > 1) fail(`type ${i}: ambiguous, lists with and without a fixed length have the same GC type`);
    return known.length ? known[0].split(',').map(Number) : [];
  };

  const done = types.map(() => null), busy = new Set(), limit = l => l.size > 0x7fffffff || l.stride > 0x7fffffff ? fail('type is larger than any block') : l;
  const item = (t, count = 0) => { // representation inside a parent, count: of a list with a fixed length
    if (t.num !== undefined) return t.num in SIZE ? { size: SIZE[t.num], align: SIZE[t.num], count } : fail('v128 is not supported');
    if (t.nullable) fail('nullable view reference (use (ref $t))');
    if (t.ht.idx === undefined || types[t.ht.idx].kind === 'func') fail('views may only contain numbers and other views');
    if (count) { const l = get(t.ht.idx, true); return { size: limit({ size: count * l.stride }).size, align: l.elemAlign, count }; }
    return { size: get(t.ht.idx).size, align: get(t.ht.idx).align, count };
  };
  const enter = i => { if (busy.has(i)) fail(`type ${i}: record contains itself`); busy.add(i); };
  const fields = (i, t, position) => t.fields.map((f, k) => { if (f.mut) fail(`type ${i}: mutable field`); return item(f.type, counts(i)[k]); });
  const up = (n, align) => Math.ceil(n / align) * align;
  const get = (i, elements = false) => {
    const t = types[i];
    if (t.kind === 'array') {
      done[i] ??= { size: 2 * index, align: index, id: ids[i] };
      if (t.elem.mut) fail(`type ${i}: mutable array`);
      if (done[i].stride !== undefined || (busy.has(i) && !elements)) return done[i]; // a list can contain itself, its pair has a known size
      enter(i); const e = item(t.elem.type, counts(i)[0]); busy.delete(i);
      return limit(Object.assign(done[i], { stride: e.size, elemAlign: e.align, counts: [e.count] }));
    }
    if (done[i]) return done[i];
    if (isVariant(types, t.start)) {
      const group = Array.from({ length: t.members }, (_, k) => t.start + k), tag = SIZE[types[t.start].fields[0].type.num];
      enter(t.start); const items = group.map(k => fields(k, types[k])); busy.delete(t.start);
      const payloads = items.flatMap(x => x.slice(1)), payload = up(tag, Math.max(1, ...payloads.map(x => x.align))), align = Math.max(tag, ...payloads.map(x => x.align));
      const size = up(payload + Math.max(0, ...payloads.map(x => x.size)), align);
      limit({ size }); group.forEach((k, n) => done[k] = { size, align, offsets: [0, payload], counts: items[n].map(x => x.count), id: ids[k], variant: { id: ids[t.start], index: n - 1, tag } });
      return done[i];
    }
    if (t.supers.length) fail(`type ${i}: a subtype which isn't the case of a variant`);
    enter(i); const items = fields(i, t); busy.delete(i);
    let size = 0, align = 1; const offsets = [];
    for (const e of items) { size = up(size, e.align); offsets.push(size); size += e.size; align = Math.max(align, e.align); }
    return done[i] = limit({ size: up(size, align), align, offsets, counts: items.map(x => x.count), id: ids[i] });
  };
  types.forEach((t, i) => { if (t.kind !== 'func') get(i); });
  return done;
}

const sections = b => { const r = new Reader(b, 8), out = []; while (r.p < b.length) { const id = r.u8(), n = r.u32(); out.push({ id, body: b.subarray(r.p, r.p + n) }); r.skip(n); } return out; };
export function viewTypes(wasm) { const s = sections(wasm).find(s => s.id === 1); return s ? parseTypes(new Reader(s.body)) : []; }

/** `schemas`: the WIT types of all blocks this module reads, see `layouts`. */
export function lower(wasm, { index = 4, aligned = true, schemas = [] } = {}) {
  if (![1, 2, 4].includes(index)) fail('--index must be 1, 2 or 4');
  if (!WebAssembly.validate(wasm)) fail('input is not a valid module');            // the type safety the lowering relies on
  const secs = sections(wasm), types = viewTypes(wasm), lay = layouts(types, index, schemas);
  const isView = t => t.ht?.idx !== undefined && types[t.ht.idx].kind !== 'func';
  // Of a value on the stack. A variant is known by its type, because a cast looks at the discriminant
  const kind = t => !isView(t) ? 'plain' : types[t.ht.idx].kind === 'array' ? 'array' : lay[t.ht.idx].variant ? 'variant' + lay[t.ht.idx].variant.id : 'record';
  const kinds = ts => ts.map(kind);
  // The value types which represent t, each one as its bytes
  const valTypes = (t, where = '') => {
    if (t.num !== undefined) return [[t.num]];
    if (isView(t)) { if (t.nullable) fail('nullable view reference (use (ref $t))'); if (where) fail(`view reference stored in a ${where}`); return kind(t) === 'array' ? [[I32], [I32]] : [[I32]]; }
    if (t.ht.idx === undefined && !ABSTRACT_OK.has(t.ht.abs)) fail('abstract GC reference (anyref, eqref, ...)');
    return [t.short ? [t.short] : [t.nullable ? 0x63 : 0x64, ...(t.ht.idx !== undefined ? sleb(t.ht.idx) : [t.ht.abs])]];
  };
  const valType = (t, where) => valTypes(t, where).flat();
  const vec = ts => { const v = ts.flatMap(t => valTypes(t)); return [...uleb(v.length), ...v.flat()]; };
  // A function returning just an array returns its address, the length is in the global "view_len"
  const viaGlobal = f => f.results.length === 1 && kind(f.results[0]) === 'array';
  const tableType = r => { const t = valType(storageType(r), 'table'), p = r.p; const f = r.u8(); r.leb(); if (f & 1) r.leb(); return [...t, ...r.raw(p)]; };
  const limits = r => { const f = r.u8(); r.leb(); if (f & 1) r.leb(); if (f & 8) r.leb(); };

  let memories = 0, globals = 0; const funcType = []; let imported = 0;
  for (const s of secs) {
    const r = new Reader(s.body);
    if (s.id === 2) for (let n = r.u32(); n--;) {
      r.skip(r.u32()); r.skip(r.u32()); const k = r.u8();
      if (k === 0) { funcType.push(r.u32()); imported++; } else if (k === 1) tableType(r); else if (k === 2) { limits(r); memories++; } else if (k === 3) { valType(storageType(r), 'global'); r.u8(); globals++; } else fail('unsupported import kind ' + k);
    }
    if (s.id === 3) for (let n = r.u32(); n--;) funcType.push(r.u32());
    if (s.id === 5) memories += r.u32();
    if (s.id === 6) globals += r.u32();
    if (s.id === 13) fail('exception tags are not supported');
    if (s.id === 0) { const nm = new TextDecoder().decode(s.body.subarray(r.u32() * 0 + r.p, r.p + s.body[0])); if (/^(reloc\.|linking)/.test(nm)) fail(`custom section "${nm}": lowering would invalidate relocations`); }
  }
  const blocks = memories, viewLen = globals; // indices of the added memory and global
  const needsGlobal = types.some(t => t.kind === 'func' && viaGlobal(t));

  // The signature is checked at run time, where a view is an i32 (or two). Otherwise an integer could become a view.
  const hasView = t => [...t.params, ...t.results].some(x => kind(x) !== 'plain'), DIRECT = 'functions with views in their signature can only be called directly';
  const indirect = (t, dynamic) => {
    if (hasView(t)) fail(DIRECT);
    if (dynamic && types.some(x => x.kind === 'func' && (!x.final || x.supers.length || x.members > 1))) fail('call_indirect with function types in a rec group or with subtypes'); // these would become equal
    return t;
  };
  const funcRef = f => { if (hasView(types[funcType[f]])) fail(DIRECT); };

  const addedTypes = []; // function types for blocks whose type contains an array
  const blockType = (params, results) => {
    const all = [...params, ...results].map(kind);
    if (!all.includes('array')) return null;
    const t = [0x60, ...vec(params), ...vec(results)], key = t.join(); let i = addedTypes.findIndex(x => x.join() === key);
    if (i < 0) i = addedTypes.push(t) - 1;
    return sleb(types.length + i);
  };

  const load = (op, natural, offset) => { const a = aligned ? Math.log2(natural) : 0; return blocks ? [op, a | 0x40, ...uleb(blocks), ...uleb(offset)] : [op, a, ...uleb(offset)]; };
  const loadIndex = off => load({ 1: 0x2d, 2: 0x2f, 4: 0x28 }[index], index, off);
  const get = i => [0x20, ...uleb(i)], set = i => [0x21, ...uleb(i)], tee = i => [0x22, ...uleb(i)];
  const GET_LEN = [0x23, ...uleb(viewLen)], SET_LEN = [0x24, ...uleb(viewLen)];
  const addConst = n => n ? [0x41, ...sleb(n), 0x6a] : [];
  const loadItem = (t, sub, off, tmp, count) => { // [address] -> [value], sub: 2 = plain, 3 = signed, 4 = unsigned
    if (isView(t) && kind(t) !== 'array') return addConst(off);
    if (count) return [...addConst(off), 0x41, ...sleb(count)];                       // elements in place
    if (kind(t) === 'array') { const p = tmp(0); return [...tee(p), ...addConst(off), ...get(p), ...loadIndex(off), 0x6a, ...get(p), ...loadIndex(off + index)]; } // address, length
    const op = { 0x7f: 0x28, 0x7e: 0x29, 0x7d: 0x2a, 0x7c: 0x2b, 0x78: sub === 3 ? 0x2c : 0x2d, 0x77: sub === 3 ? 0x2e : 0x2f }[t.num];
    return load(op, SIZE[t.num], off);
  };
  const arrayGet = (ti, sub, tmp) => { // [address, length, index] -> [value]
    const n = lay[ti].stride, sh = Math.log2(n), idx = tmp(0), len = tmp(1);
    const scale = n === 1 ? [] : Number.isInteger(sh) ? [0x41, sh, 0x74] : [0x41, ...sleb(n), 0x6c];
    return [...set(idx), ...set(len),
      ...get(idx), ...get(len), 0x4f, 0x04, 0x40, 0x00, 0x0b,                          // idx >= length: trap
      ...get(idx), ...scale, 0x6a, ...loadItem(types[ti].elem.type, sub, 0, tmp, lay[ti].counts[0])];
  };
  const isCase = v => v.index < 0 ? [0x1a, 0x41, 1] : [...load({ 1: 0x2d, 2: 0x2f, 4: 0x28 }[v.tag], v.tag, 0), 0x41, ...sleb(v.index), 0x46]; // [address] -> [condition]

  // Copies one expression, replacing GC instructions. Returns the new bytes. Tracks the kinds of all values
  // on the stack, because an array takes two of them. The input is valid, so this needs no error checks.
  const expr = (r, { results = [], locals = [], tmp } = {}) => {
    const out = [], stack = [], ctl = [{ height: 0, label: kinds(results), results: kinds(results) }];
    const top = () => ctl.at(-1), push = (...k) => stack.push(...k);
    const pop = (n = 1) => { let k; while (n--) k = stack.length > top().height ? stack.pop() : undefined; return k; }; // undefined: unreachable code
    const dead = () => { stack.length = top().height; };
    const label = n => ctl[ctl.length - 1 - n], lenResult = viaGlobal({ results });
    const leaves = n => lenResult && n === ctl.length - 1; // branch out of a function returning an array
    const call = f => { pop(f.params.length); push(...kinds(f.results)); return viaGlobal(f); };
    while (ctl.length) {
      const at = r.p, op = r.u8(); let rep = null, after = [];
      if (op === 0x02 || op === 0x03 || op === 0x04) {
        const c = r.b[r.p]; let params = [], res = [];
        if (c === 0x40) r.p++; else if (c === 0x63 || c === 0x64 || (c >= 0x68 && c <= 0x7f)) { res = [storageType(r)]; rep = [op, ...valType(res[0])]; } else ({ params, results: res } = types[r.s33()]);
        const own = blockType(params, res); if (own) rep = [op, ...own];
        if (op === 0x04) pop(); pop(params.length);
        ctl.push({ height: stack.length, params: kinds(params), label: kinds(op === 0x03 ? params : res), results: kinds(res) }); push(...kinds(params));
      } else if (op === 0x05) { dead(); push(...top().params); }
      else if (op === 0x0b) { dead(); const f = ctl.pop(); push(...f.results); if (!ctl.length && lenResult) rep = [...SET_LEN, op]; }
      else if (op === 0x0c) { if (leaves(r.u32())) rep = [...SET_LEN, ...r.raw(at)]; dead(); }
      else if (op === 0x0d) {
        const n = r.u32(); pop(); if (leaves(n)) { const c = tmp(0); rep = [...set(c), ...SET_LEN, ...get(c), ...r.raw(at), ...GET_LEN]; }
        const l = label(n).label; pop(l.length); push(...l);
      }
      else if (op === 0x0e) { for (let n = r.u32() + 1; n--;) if (leaves(r.u32())) fail('br_table out of a function returning an array'); dead(); }
      else if (op === 0x0f) { if (lenResult) rep = [...SET_LEN, op]; dead(); }
      else if (op === 0x10) { if (call(types[funcType[r.u32()]])) after = GET_LEN; }
      else if (op === 0x11) { const t = indirect(types[r.u32()], true); r.leb(); pop(); call(t); }
      else if (op === 0x14) { pop(); call(indirect(types[r.u32()])); }
      else if (op === 0x12) { r.leb(); dead(); }                                      // tail calls: the callee has set the length
      else if (op === 0x13 || op === 0x15) { indirect(types[r.u32()], op === 0x13); if (op === 0x13) r.leb(); dead(); }
      else if (op === 0x1a) { if (pop() === 'array') rep = [op, op]; }
      else if (op === 0x1b) { pop(2); push(pop()); }
      else if (op === 0x1c) {
        r.u32(); const t = storageType(r); pop(3); push(kind(t)); rep = [op, 1, ...valTypes(t)[0]];
        if (kind(t) === 'array') { const [c, l2, a2, l1] = [0, 1, 2, 3].map(tmp); rep = [...set(c), ...set(l2), ...set(a2), ...set(l1), ...get(a2), ...get(c), ...rep, ...get(l1), ...get(l2), ...get(c), ...rep]; }
      }
      else if (op >= 0x20 && op <= 0x22) {
        const { type, at: i } = locals[r.u32()], k = kind(type); if (op !== 0x20) pop(); if (op !== 0x21) push(k);
        rep = k !== 'array' ? [op, ...uleb(i)] : { 0x20: [...get(i), ...get(i + 1)], 0x21: [...set(i + 1), ...set(i)], 0x22: [...set(i + 1), ...tee(i), ...get(i + 1)] }[op];
      }
      else if (op === 0x24 || op === 0x26) { r.leb(); pop(op === 0x24 ? 1 : 2); }
      else if (op === 0x25 || op === 0x40) { r.leb(); pop(); push('plain'); }
      else if (op === 0x23 || op === 0x3f || op === 0x41 || op === 0x42) { r.leb(); push('plain'); }
      else if (op === 0xd2) { funcRef(r.u32()); push('plain'); }
      else if (op >= 0x28 && op <= 0x3e) { if (r.u32() & 0x40) r.leb(); r.leb(); if (op <= 0x35) { pop(); push('plain'); } else pop(2); }
      else if (op === 0x43 || op === 0x44) { r.skip(op === 0x43 ? 4 : 8); push('plain'); }
      else if (op >= 0x45 && op <= 0xc4) { pop(op === 0x45 || op === 0x50 || (op >= 0x67 && op <= 0x69) || (op >= 0x79 && op <= 0x7b) || (op >= 0x8b && op <= 0x91) || (op >= 0x99 && op <= 0x9f) || op >= 0xa7 ? 1 : 2); push('plain'); }
      else if (op === 0xd0) { const h = heapType(r); valType({ nullable: true, ht: h }); push('plain'); }
      else if (op === 0xd1) { const k = pop(); if (k && k !== 'plain') fail('ref.is_null on a view, which is never null'); push('plain'); }
      else if (op === 0xfc) {
        const s = r.u32(); if (s > 17) fail('unknown instruction 0xfc ' + s);
        for (let n = [0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 2, 1, 2, 1, 2, 1, 1, 1][s]; n--;) r.leb();
        pop([1, 1, 1, 1, 1, 1, 1, 1, 3, 0, 3, 3, 3, 0, 3, 2, 0, 3][s]); if (s <= 7 || s === 15 || s === 16) push('plain');
      }
      else if (op === 0xfb) {
        const s = r.u32();
        if (s >= 2 && s <= 4) { const t = r.u32(), f = r.u32(), type = types[t].fields[f].type; pop(); push(kind(type)); rep = loadItem(type, s, lay[t].offsets[f], tmp, lay[t].counts[f]); }
        else if (s >= 11 && s <= 13) { const t = r.u32(); pop(2); push(kind(types[t].elem.type)); rep = arrayGet(t, s - 9, tmp); }
        else if (s === 15) { pop(); push('plain'); const l = tmp(0); rep = [...set(l), 0x1a, ...get(l)]; }
        else if (s >= 20 && s <= 25) {
          const branch = s >= 24; let n = 0; if (branch) { r.u8(); n = r.u32(); heapType(r); }
          const ht = heapType(r), v = lay[ht.idx]?.variant, k = kind({ ht }), from = stack.length > top().height ? stack.at(-1) : k, p = tmp(0);
          if (!v || from !== k) fail(['ref.test', 'ref.cast', 'br_on_cast'][s - 20 >> 1] + ' is only in the view profile for the cases of a variant');
          if (s <= 21) { pop(); push('plain'); rep = isCase(v); }
          else if (s <= 23) { pop(); push(k); rep = [...tee(p), ...isCase(v), 0x45, 0x04, 0x40, 0x00, 0x0b, ...get(p)]; } // otherwise: trap
          else { const l = label(n).label; pop(l.length); push(...l); rep = [...tee(p), ...get(p), ...isCase(v), ...(s === 25 ? [0x45] : []), 0x0d, ...uleb(n)]; }
        }
        else fail(({ 0: 'struct.new', 1: 'struct.new_default', 5: 'struct.set', 6: 'array.new', 7: 'array.new_default', 8: 'array.new_fixed', 9: 'array.new_data', 10: 'array.new_elem', 14: 'array.set', 16: 'array.fill', 17: 'array.copy' }[s] ?? `GC instruction 0xfb ${s}`) + ' is not in the view profile');
      }
      else if (op === 0xd3) fail('ref.eq is not in the view profile');
      else if (op === 0x00) dead();
      else if (op !== 0x01) fail('unsupported instruction 0x' + op.toString(16));
      for (const b of rep ?? r.raw(at)) out.push(b);
      for (const b of after) out.push(b);
    }
    return out;
  };

  const vecOf = (r, f) => { const n = r.u32(), o = uleb(n); for (let i = 0; i < n; i++) for (const b of f(i)) o.push(b); return o; };
  const func = (r, type) => {
    r.u32(); const locals = [], decl = []; let next = 0, temps = 0;
    const local = type => { locals.push({ type, at: next }); next += valTypes(type).length; };
    type.params.forEach(local); const params = next;
    for (let g = r.u32(); g--;) { let c = r.u32(); const t = storageType(r); while (c--) local(t); }
    for (const l of locals) if (l.at >= params) for (const t of valTypes(l.type)) { const d = decl.at(-1); if (d && d[1].join() === t.join()) d[0]++; else decl.push([1, t]); }
    const code = expr(r, { results: type.results, locals, tmp: k => { temps = Math.max(temps, k + 1); return next + k; } });
    if (temps) decl.push([temps, [I32]]);
    const body = [...uleb(decl.length), ...decl.flatMap(([n, t]) => [...uleb(n), ...t]), ...code];
    return [...uleb(body.length), ...body];
  };
  // Nothing in here has to change, but it must not contain a view, or refer to a function with one
  for (const s of secs) {
    const r = new Reader(s.body), times = f => { for (let n = r.u32(); n--;) f(); }, element = () => valType(storageType(r), 'table');
    if (s.id === 4) times(() => { const init = r.b[r.p] === 0x40; if (init) r.skip(2); tableType(r); if (init) expr(r); });
    if (s.id === 9) times(() => {
      const form = r.u32(); if (form > 7) fail('unknown kind of element segment');
      if (!(form & 1)) { if (form & 2) r.leb(); expr(r); }                              // active: table and position
      if (form & 4) { if (form & 3) element(); times(() => expr(r)); } else { if (form & 3) r.u8(); times(() => funcRef(r.u32())); }
    });
    if (s.id === 7) times(() => { const n = r.u32(), at = r.p; r.skip(n); const text = new TextDecoder().decode(r.raw(at)); r.u8(); r.leb(); if (text === 'blocks' || (needsGlobal && text === 'view_len')) fail(`the export "${text}" is reserved`); });
  }
  const codeSection = secs.find(s => s.id === 10);                                     // first, it adds types
  const codeReader = codeSection && new Reader(codeSection.body);
  const code = codeSection && vecOf(codeReader, i => func(codeReader, types[funcType[imported + i]]));

  const out = [0, 97, 115, 109, 1, 0, 0, 0];
  const emit = (id, body) => { out.push(id, ...uleb(body.length)); for (const b of body) out.push(b); };
  const name = n => { const b = new TextEncoder().encode(n); return [...uleb(b.length), ...b]; };
  const extra = { 5: [[0, 1]], 7: [[...name('blocks'), 2, ...uleb(blocks)]] };         // (memory (export "blocks") 1)
  if (needsGlobal) { extra[6] = [[I32, 1, 0x41, 0, 0x0b]]; extra[7].push([...name('view_len'), 3, ...uleb(viewLen)]); }
  const append = (id, n = 0, rest = []) => { emit(id, [...uleb(n + (extra[id]?.length ?? 0)), ...rest, ...(extra[id] ?? []).flat()]); delete extra[id]; };
  const ORDER = [1, 2, 3, 4, 5, 13, 6, 7, 8, 9, 12, 10, 11], rank = id => ORDER.indexOf(id);
  for (const s of secs) {
    const r = new Reader(s.body);
    if (s.id) for (const id of [5, 6, 7]) if (extra[id] && rank(s.id) > rank(id)) append(id);
    if (s.id === 1) emit(1, [...uleb(types.length + addedTypes.length), ...types.flatMap(t => t.kind !== 'func' ? [0x60, 0, 0]  // view types become unused () -> () so indices stay valid
      : [0x60, ...vec(t.params), ...(viaGlobal(t) ? [1, I32] : vec(t.results))]), ...addedTypes.flat()]);
    else if (s.id === 5 || s.id === 7) { const n = r.u32(); append(s.id, n, s.body.subarray(r.p)); }
    else if (s.id === 6) { const n = r.u32(), o = []; for (let i = n; i--;) { const t = valType(storageType(r), 'global'), m = r.u8(); o.push(...t, m, ...expr(r)); } append(6, n, o); }
    else if (s.id === 10) emit(10, code);
    else if (s.id === 0 && new TextDecoder().decode(s.body.subarray(0, 5)) === '\x04name') { // indices of locals have changed: drop their names
      const o = [...s.body.subarray(0, 5)]; r.skip(5); while (r.p < r.end) { const p = r.p, id = r.u8(); r.skip(r.u32()); if (id !== 2) o.push(...r.raw(p)); } emit(0, o);
    }
    else emit(s.id, s.body);
  }
  for (const id of [5, 6, 7]) if (extra[id]) append(id);
  const result = new Uint8Array(out);
  if (!WebAssembly.validate(result)) fail('internal error: output does not validate');
  return result;
}

/** The two values {address, length} which represent the list with its pair at `at`, to call an export. */
export function descriptor(memory, at, index = 4) {
  const dv = new DataView(memory), rd = p => index === 1 ? dv.getUint8(p) : index === 2 ? dv.getUint16(p, true) : dv.getUint32(p, true);
  return [at + rd(at), rd(at + index)];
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

/** Like `verifyBlock`, but with the WIT type: this checks `bool`, `char`, `enum`, `flags`, discriminants and UTF-8 as well, as #773
 *  requires it. The same rules as `Schema::check` in Rust, so the data of different lists must not overlap. */
export function checkBlock(schema, bytes, { index = 4, aligned = true } = {}) {
  const root = parseSchema(schema), types = gcTypes([root]), lay = layouts(types, index, [schema]);
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.length), utf8 = new TextDecoder('utf-8', { fatal: true });
  const rd = (p, size) => size === 1 ? dv.getUint8(p) : size === 2 ? dv.getUint16(p, true) : dv.getUint32(p, true);
  const all = (n, f) => { for (let k = 0; k < n; k++) if (!f(k)) return false; return true; };
  const size = n => n.num !== undefined ? SIZE[n.num] : n.count ? n.count * lay[n.gc].stride : lay[n.gc].size;
  let budget = bytes.length - size(root); if (budget < 0) return false;
  const visit = (n, p) => {
    switch (n.kind) {
      case 'number': return true;
      case 'bool': return rd(p, 1) <= 1;
      case 'char': { const c = rd(p, 4); return c < 0xd800 || (c > 0xdfff && c < 0x110000); }
      case 'enum': case 'flags': return rd(p, SIZE[n.num]) <= n.max;                 // the last case, or all flags
      case 'record': return all(n.fields.length, k => visit(n.fields[k], p + lay[n.gc].offsets[k]));
      case 'variant': { const k = rd(p, lay[n.gc].variant.tag); return k < n.cases.length && (!n.cases[k] || visit(n.cases[k], p + lay[n.gc].offsets[1])); }
      case 'array': return all(n.count, k => visit(n.element, p + k * lay[n.gc].stride));
    }
    const delta = rd(p, index), count = rd(p + index, index), start = p + delta, used = count * lay[n.gc].stride; // list or string
    if (!count) return true;                                                          // the position has no meaning
    if (delta < 2 * index || start + used > bytes.length || used > budget || (aligned && start % lay[n.gc].elemAlign)) return false;
    budget -= used;
    if (n.kind === 'list') return n.element.kind === 'number' || all(count, k => visit(n.element, start + k * lay[n.gc].stride));
    try { utf8.decode(bytes.subarray(start, start + used)); return true; } catch { return false; }
  };
  return visit(root, 0);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const a = process.argv.slice(2), files = [], options = { schemas: [] };
  for (let i = 0; i < a.length; i++) {
    if (a[i] === '--index') options.index = +a[++i]; else if (a[i] === '--unaligned') options.aligned = false;
    else if (a[i] === '--schema') options.schemas.push(Uint8Array.from(a[++i]?.match(/../g) ?? [], b => parseInt(b, 16)));
    else files.push(a[i]);
  }
  const [src, dst] = files;
  if (!dst) { console.error('usage: gcview.mjs in.wasm out.wasm [--index 1|2|4] [--unaligned] [--schema <hex>]..'); process.exit(2); }
  try { const o = lower(readFileSync(src), options); writeFileSync(dst, o); console.log(`${dst}: ${o.length} bytes`); } catch (e) { console.error(e.message); process.exit(1); }
}
