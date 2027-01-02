// The WIT type of a block, as described by the module `schema` of flat-types-rust, and the GC types a guest sees.
// These are the canonical types of the `gc` option proposed in WebAssembly/component-model#773 (at e2eac9d):
// immutable, final and each in its own rec group, except for a variant: its rec group has an open base type with the
// discriminant, followed by a final subtype for each case.

const fail = m => { throw new Error('schema: ' + m); };
const I8 = 0x78, I16 = 0x77, I32 = 0x7f;
const NUMBERS = { 0x7e: I8, 0x7d: I8, 0x7c: I16, 0x7b: I16, 0x7a: I32, 0x79: I32, 0x78: 0x7e, 0x77: 0x7e, 0x76: 0x7d, 0x75: 0x7c };
const SIGNED = new Set([0x7e, 0x7c]);
const tag = count => count <= 0x100 ? I8 : count <= 0x10000 ? I16 : I32;

/** The same rules as `Schema::parse` in Rust. Each node has a `kind`, numbers have their GC type in `num`. */
export function parseSchema(bytes) {
  let p = 0;
  const byte = () => p < bytes.length ? bytes[p++] : fail('unexpected end');
  const number = () => { let r = 0, m = 1, b; do { b = byte(); r += (b & 127) * m; m *= 128; } while (b & 128 && m < 2 ** 35); return r && r < 2 ** 32 && (b || m === 128) && b < 128 ? r : fail('invalid number'); };
  const optional = depth => { const b = byte(); return b === 0 ? null : b === 1 ? node(depth) : fail('invalid option'); };
  const node = depth => {
    if (!depth--) fail('nested too deeply');
    const c = byte();
    if (c in NUMBERS) return { kind: 'number', num: NUMBERS[c], signed: SIGNED.has(c) };
    switch (c) {
      case 0x7f: return { kind: 'bool', num: I8 };
      case 0x74: return { kind: 'char', num: I32 };
      case 0x73: return { kind: 'string' };
      case 0x72: return { kind: 'record', fields: Array.from({ length: number() }, () => node(depth)) };
      case 0x71: return { kind: 'variant', cases: Array.from({ length: number() }, () => optional(depth)) };
      case 0x70: return { kind: 'list', element: node(depth) };
      case 0x67: return { kind: 'array', element: node(depth), count: number() };
      case 0x6e: { const n = number(); if (n > 32) fail('more than 32 flags'); return { kind: 'flags', num: n <= 8 ? I8 : n <= 16 ? I16 : I32, max: 2 ** n - 1 }; }
      case 0x6d: { const n = number(); return { kind: 'enum', num: tag(n), max: n - 1 }; }
      case 0x6b: return { kind: 'variant', cases: [null, node(depth)] };
      case 0x6a: return { kind: 'variant', cases: [optional(depth), optional(depth)] };
      default: return fail('unknown type 0x' + c.toString(16));
    }
  };
  const root = node(64);
  return p === bytes.length ? root : fail('trailing bytes');
}

/** All GC types for these WIT types. `inline` has the length of a list with a fixed length for each field (or element):
 *  it is stored in place, but its GC type is the same as of any other list. `node.gc` is the index of the type. */
export function gcTypes(roots) {
  const types = [], known = new Map();
  const add = group => {
    const key = JSON.stringify(group), start = types.length;
    if (known.has(key)) return known.get(key);
    group.forEach((t, i) => types.push({ ...t, supers: i ? [start] : [], start, members: group.length }));
    known.set(key, start); return start;
  };
  const struct = (nodes, final, first = []) => { const f = nodes.map(field); return { kind: 'struct', final, fields: [...first, ...f.map(x => x.field)], inline: [...first.map(() => 0), ...f.map(x => x.inline)] }; };
  const field = n => {
    if (n.num !== undefined) return { field: { type: { num: n.num }, mut: false }, inline: 0 };
    if (n.kind === 'record') n.gc = add([struct(n.fields, true)]);
    else if (n.kind === 'variant') { const d = { type: { num: tag(n.cases.length) }, mut: false }; n.gc = add([struct([], false, [d]), ...n.cases.map(c => struct(c ? [c] : [], true, [d]))]); }
    else { const e = n.kind === 'string' ? { field: { type: { num: I8 }, mut: false }, inline: 0 } : field(n.element); n.gc = add([{ kind: 'array', final: true, elem: e.field, inline: [e.inline] }]); }
    return { field: { type: { nullable: false, ht: { idx: n.gc } }, mut: false }, inline: n.count ?? 0 };
  };
  for (const r of roots) r.type = field(r).field.type;
  return types;
}

/** The types as WAT, named $t0, $t1, .. */
export function typesToWat(types) {
  const NAME = { 0x78: 'i8', 0x77: 'i16', 0x7f: 'i32', 0x7e: 'i64', 0x7d: 'f32', 0x7c: 'f64' };
  const ref = t => NAME[t.num] ?? `(ref $t${t.ht.idx})`;
  const one = (t, i) => {
    const body = t.kind === 'array' ? `(array ${ref(t.elem.type)})` : `(struct ${t.fields.map(f => `(field ${ref(f.type)})`).join(' ')})`;
    return `(type $t${i} ${t.members === 1 ? body : t.final ? `(sub final $t${t.start} ${body})` : `(sub ${body})`})`;
  };
  return types.map((t, i) => t.start !== i ? '' : t.members === 1 ? one(t, i) : `(rec ${types.slice(i, i + t.members).map((m, k) => one(m, i + k)).join(' ')})`).filter(Boolean).join('\n');
}
