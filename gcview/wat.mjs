// Test helper: assembles the small WAT subset used here (unfolded instructions).
const enc = new TextEncoder();
export const uleb = n => { if (!(n >= 0 && n < 2 ** 53)) throw Error('number ' + n); const o = []; do { let b = n % 128; n = Math.floor(n / 128); if (n) b |= 128; o.push(b); } while (n); return o; };
export const sleb = v => { v = BigInt(v); const o = []; for (;;) { const b = Number(v & 127n); v >>= 7n; if ((v === 0n && !(b & 64)) || (v === -1n && b & 64)) { o.push(b); return o; } o.push(b | 128); } };
const vec = a => [...uleb(a.length), ...a.flat()];
const str = s => { const b = [...enc.encode(s)]; return [...uleb(b.length), ...b]; };
const sec = (id, items) => items.length ? (b => [id, ...uleb(b.length), ...b])(vec(items)) : [];
function parse(src) {
  const toks = src.replace(/;;.*$/gm, '').match(/"[^"]*"|[()]|[^\s()"]+/g); let p = 0;
  const list = () => { const o = []; while (toks[p] !== ')') { if (toks[p] === undefined) throw Error('unbalanced'); if (toks[p] === '(') { p++; o.push(list()); } else o.push(toks[p++]); } p++; return o; };
  p++; return list();
}
const NUM = { i32: 0x7f, i64: 0x7e, f32: 0x7d, f64: 0x7c, i16: 0x77, i8: 0x78, anyref: 0x6e, eqref: 0x6d, funcref: 0x70 };
const OPS = { unreachable: 0, nop: 1, end: 0xb, else: 5, return: 0xf, drop: 0x1a, 'ref.eq': 0xd3, 'i32.eqz': 0x45, 'i32.eq': 0x46, 'i32.ne': 0x47, 'i32.lt_s': 0x48, 'i32.lt_u': 0x49, 'i32.ge_u': 0x4f, 'f32.gt': 0x5e, 'i32.add': 0x6a, 'i32.sub': 0x6b, 'i32.mul': 0x6c, 'i64.shr_u': 0x88, 'i32.wrap_i64': 0xa7, 'i64.extend_i32_u': 0xad, 'i32.reinterpret_f32': 0xbc, 'i64.reinterpret_f64': 0xbd };
const GC = { 'struct.new': 0, 'struct.get': 2, 'struct.get_s': 3, 'struct.get_u': 4, 'struct.set': 5, 'array.new_fixed': 8, 'array.get': 11, 'array.get_s': 12, 'array.get_u': 13, 'array.len': 15, 'ref.test': 20, 'ref.cast': 22, br_on_cast: 24, br_on_cast_fail: 25 };
export function assemble(src) {
  const [, ...forms] = parse(src);
  const names = { type: {}, func: {}, global: {} }, types = [], sigs = new Map(), funcs = [], mems = [], exps = [], globals = [];
  const idx = (k, t) => t[0] === '$' ? (names[k][t] ?? (() => { throw Error(`unknown ${k} ${t}`); })()) : +t;
  const ty = t => Array.isArray(t) ? (t[1] === 'null' ? [0x63, ...sleb(idx('type', t[2]))] : [0x64, ...sleb(idx('type', t[1]))]) : [NUM[t] ?? (() => { throw Error('type ' + t); })()];
  const fld = t => Array.isArray(t) && t[0] === 'mut' ? [...ty(t[1]), 1] : [...ty(t), 0];
  let typeCount = 0; // entries of the type section can be groups
  const group = f => f[0] === 'rec' ? f.slice(1) : f[0] === 'type' ? [f] : [];
  for (const f of forms) for (const t of group(f)) names.type[t[1]] = typeCount++;
  const comp = d => d[0] === 'sub' ? [d.includes('final') ? 0x4f : 0x50, ...vec(d.slice(1, -1).filter(x => x !== 'final').map(x => uleb(idx('type', x)))), ...comp(d.at(-1))]
    : d[0] === 'func' ? [0x60, ...['param', 'result'].flatMap(k => vec(d.slice(1).filter(x => x[0] === k).flatMap(x => x.slice(1)).map(ty)))] : d[0] === 'array' ? [0x5e, ...fld(d[1])] : [0x5f, ...vec(d.slice(1).map(x => fld(x[1])))];
  for (const f of forms) if (group(f).length) types.push([...(f[0] === 'rec' ? [0x4e, ...uleb(f.length - 1)] : []), ...group(f).flatMap(t => comp(t[2]))]);
  for (const f of forms) if (f[0] === 'memory') mems.push(f[1] === 'i64' ? [4, ...uleb(+f[2])] : [0, ...uleb(+f[1])]);
  let g = 0; for (const f of forms) if (f[0] === 'global') names.global[f[1]] = g++;
  for (const f of forms) if (f[0] === 'func') {
    let p = 1; const F = { locals: {}, params: [], results: [], decl: [], body: [] };
    if (typeof f[p] === 'string' && f[p][0] === '$') names.func[f[p++]] = funcs.length;
    let n = 0;
    for (; Array.isArray(f[p]); p++) {
      const [k, ...r] = f[p];
      if (k === 'export') exps.push([...str(r[0].slice(1, -1)), 0, ...uleb(funcs.length)]);
      else if (k === 'result') F.results.push(...r.map(ty));
      else { if (typeof r[0] === 'string' && r[0][0] === '$') F.locals[r.shift()] = n; for (const t of r) { (k === 'param' ? F.params : F.decl).push(ty(t)); n++; } }
    }
    F.body = f.slice(p); const s = [0x60, ...vec(F.params), ...vec(F.results)], key = s.join();
    if (!sigs.has(key)) { sigs.set(key, typeCount++); types.push(s); }
    F.type = sigs.get(key); funcs.push(F);
  }
  const code = (toks, locals) => {
    const o = [], labels = []; let p = 0; const nx = () => toks[p++];
    const lbl = t => t[0] === '$' ? labels.length - 1 - labels.lastIndexOf(t) : +t, loc = t => t[0] === '$' ? locals[t] : +t;
    while (p < toks.length) {
      const op = nx();
      if (op === 'block' || op === 'loop' || op === 'if') { labels.push(typeof toks[p] === 'string' && toks[p][0] === '$' ? nx() : ''); o.push({ block: 2, loop: 3, if: 4 }[op], ...(Array.isArray(toks[p]) ? ty(nx()[1]) : [0x40])); }
      else if (op === 'end') { labels.pop(); o.push(0xb); }
      else if (op === 'br' || op === 'br_if') o.push(op === 'br' ? 0xc : 0xd, ...uleb(lbl(nx())));
      else if (op === 'br_table') { const l = []; while (/^(\d|\$)/.test(toks[p])) l.push(uleb(lbl(nx()))); o.push(0xe, ...uleb(l.length - 1), ...l.flat()); }
      else if (op === 'call_indirect' || op === 'return_call_indirect') o.push(op === 'call_indirect' ? 0x11 : 0x13, ...uleb(idx('type', nx()[1])), 0);
      else if (op === 'call_ref' || op === 'return_call_ref') o.push(op === 'call_ref' ? 0x14 : 0x15, ...uleb(idx('type', nx())));
      else if (op === 'return_call' || op === 'ref.func') o.push(op === 'ref.func' ? 0xd2 : 0x12, ...uleb(idx('func', nx())));
      else if (op === 'table.set' || op === 'table.get') o.push(op === 'table.set' ? 0x26 : 0x25, 0);
      else if (op === 'i32.load' || op === 'i32.store') o.push(op === 'i32.load' ? 0x28 : 0x36, 0, 0);
      else if (op === 'call') o.push(0x10, ...uleb(idx('func', nx())));
      else if (op === 'select' && Array.isArray(toks[p])) o.push(0x1c, 1, ...ty(nx()[1]));
      else if (/^local\./.test(op)) o.push({ 'local.get': 0x20, 'local.set': 0x21, 'local.tee': 0x22 }[op], ...uleb(loc(nx())));
      else if (/^global\./.test(op)) o.push(op === 'global.get' ? 0x23 : 0x24, ...uleb(idx('global', nx())));
      else if (op === 'i32.const') o.push(0x41, ...sleb(nx()));
      else if (op === 'i64.const') o.push(0x42, ...sleb(nx()));
      else if (op === 'f64.const') o.push(0x44, ...new Uint8Array(new Float64Array([+nx()]).buffer));
      else if (op === 'f32.const') o.push(0x43, ...new Uint8Array(new Float32Array([+nx()]).buffer));
      else if (op === 'ref.null') o.push(0xd0, ...sleb(idx('type', nx())));
      else if (op in GC) { o.push(0xfb, ...uleb(GC[op])); if (op === 'ref.test' || op === 'ref.cast') o.push(...sleb(idx('type', nx()[1]))); else if (/^br_on/.test(op)) { o.push(0, ...uleb(lbl(nx()))); for (let k = 2; k--;) o.push(...sleb(idx('type', nx()[1]))); } else if (op !== 'array.len') { o.push(...uleb(idx('type', nx()))); if (/^struct\.[gs]et/.test(op) || op === 'array.new_fixed') o.push(...uleb(+nx())); } }
      else if (op in OPS) o.push(OPS[op]); else throw Error('op ' + op);
    }
    return [...o, 0xb];
  };
  for (const f of forms) if (f[0] === 'global') globals.push([...fld(f[2]), ...code(f.slice(3).flat(), {})]);
  const tables = forms.filter(f => f[0] === 'table').map(f => f[3] ? [0x40, 0, ...ty(f[2]), 0, ...uleb(+f[1]), ...code(f[3], {})] : [...ty(f[2]), 0, ...uleb(+f[1])]);
  const elems = forms.filter(f => f[0] === 'elem').map(f => f[1] === 'declare' ? [3, 0, ...vec(f.slice(2).map(x => uleb(idx('func', x))))] : [0, ...code(f[1], {}), ...vec(f.slice(2).map(x => uleb(idx('func', x))))]);
  const bodies = funcs.map(F => { const b = [...vec(F.decl.map(t => [1, ...t])), ...code(F.body, F.locals)]; return [...uleb(b.length), ...b]; });
  return new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, ...sec(1, types), ...sec(3, funcs.map(F => uleb(F.type))), ...sec(4, tables), ...sec(5, mems), ...sec(6, globals), ...sec(7, exps), ...sec(9, elems), ...sec(10, bodies)]);
}
