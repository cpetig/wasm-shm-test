// Hostile guests. A view must not give access to anything else than its value: `lower` has to reject a module, or it behaves as with
// real GC objects (V8). 1. known attacks, 2. random changes of valid guests. Each of them runs with real GC objects, and as a view
// in two different surroundings: other contents around the block, and a different address. The results must be equal.
// node hostile-test.mjs [seconds]: how long to try random changes (default 5)
import { spawn } from 'node:child_process';
import { writeSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import { createInterface } from 'node:readline';
import { fileURLToPath, pathToFileURL } from 'node:url';
import assert from 'node:assert/strict';
import { assemble } from './wat.mjs';
import { lower } from './gcview.mjs';
import { flat, gcObject, generator, root, run, typed } from './values.mjs';

const LIST = typed(Uint8Array.from([0x70, 0x72, 4, 0x79, 0x73, 0x6b, 0x73, 0x67, 0x7b, 2])); // list<tuple<u32, string, option<string>, list<u16, 2>>>
const VALUE = [[7, [65, 66], [1, [67, 68, 69]], [1, 2]], [0x10000, [], [0], [3, 4]], [9, [70], [1, []], [5, 6]]];
const TYPES = `(type $s (array i8)) (rec (type $o (sub (struct (field i8)))) (type $none (sub final $o (struct (field i8)))) (type $some (sub final $o (struct (field i8) (field (ref $s))))))
  (type $p (array i16)) (type $r (struct (field i32) (field (ref $s)) (field (ref $o)) (field (ref $p)))) (type $l (array (ref $r)))`;

// ---- a guest which uses everything the pass has to track, as the origin of random changes
const SOUP = `(module ${TYPES} (type $int (func (param i32) (result i32))) (type $int2 (func (param i32 i32) (result i32)))
  (memory 1) (global $g (mut i32) (i32.const 3)) (global $h (mut i32) (i32.const 0)) (table 4 funcref) (elem (i32.const 0) $inc $double) (elem declare $inc)
  (func $inc (param $x i32) (result i32) local.get $x i32.const 1 i32.add)
  (func $double (param $x i32) (result i32) local.get $x local.get $x i32.add)
  (func $row (param $l (ref $l)) (param $i i32) (result (ref $r)) local.get $l local.get $i array.get $l)
  (func $name (param $r (ref $r)) (result (ref $s)) local.get $r struct.get $r 1)
  (func $note (param $r (ref $r)) (param $d (ref $s)) (result (ref $s)) (local $o (ref $o)) local.get $r struct.get $r 2 local.set $o
    block $none (result (ref $o)) local.get $o br_on_cast_fail $none (ref $o) (ref $some) struct.get $some 1 return end drop local.get $d)
  (func $pick (param $a (ref $s)) (param $b (ref $s)) (param $c i32) (result (ref $s)) local.get $a local.get $c br_if 0 drop local.get $a local.get $b local.get $c select (result (ref $s)))
  (func $tail (param $r (ref $r)) (result (ref $s)) local.get $r return_call $name)
  (func $last (param $s (ref $s)) (result i32) local.get $s array.len i32.eqz if i32.const -1 return end local.get $s local.get $s array.len i32.const 1 i32.sub array.get_u $s)
  (func (export "a") (param $l (ref $l)) (param $i i32) (result i32) (local $r (ref $r)) (local $s (ref $s)) (local $t i32)
    local.get $l local.get $i call $row local.tee $r call $name local.tee $s array.len local.set $t
    local.get $s local.get $r local.get $s call $note local.get $i call $pick call $last local.get $t i32.add local.get $r struct.get $r 0 i32.add)
  (func (export "b") (param $l (ref $l)) (param $i i32) (result i32) (local $o (ref $o))
    local.get $l local.get $i array.get $l struct.get $r 2 local.set $o
    block $hit (result (ref $some)) local.get $o br_on_cast $hit (ref $o) (ref $some) ref.test (ref $none) local.get $o struct.get_u $o 0 i32.sub return end struct.get $some 1 call $last)
  (func (export "c") (param $l (ref $l)) (param $i i32) (result i32) (local $p (ref $p))
    local.get $l local.get $i call $row struct.get $r 3 local.tee $p i32.const 0 array.get_u $p local.get $p i32.const 1 array.get_s $p i32.mul local.get $p array.len i32.add)
  (func (export "d") (param $l (ref $l)) (param $i i32) (result i32)
    local.get $i i32.const 20 i32.add i32.const 0 call_indirect (type $int) i32.const 1 call_indirect (type $int) global.get $g i32.add global.set $h
    i32.const 2 ref.func $inc table.set local.get $i i32.const 2 call_indirect (type $int) global.get $h i32.add local.get $l array.len i32.add)
  (func (export "e") (param $l (ref $l)) (param $i i32) (result i32) (local $x i32)
    block $out (result i32) block $2 block $1 block $0 local.get $i br_table $0 $1 $2 end
      local.get $l local.get $i call $row call $tail array.len br $out end
      local.get $l local.get $i array.get $l struct.get $r 2 ref.cast (ref $some) struct.get $some 1 i32.const 0 array.get_u $s br $out end
      local.get $l local.get $i array.get $l struct.get $r 0 end
    local.tee $x i32.const 8 local.get $x i32.store i32.const 8 i32.load i32.add)
  (func (export "f") (param $l (ref $l)) (param $i i32) (result i32) (local $r (ref $r))
    local.get $l i32.const 2 call $row local.set $r local.get $i if (result (ref $s)) local.get $r call $name else local.get $l local.get $i call $row call $name end
    local.get $r struct.get $r 1 drop array.len local.get $i ref.func $inc call_ref $int i32.add))`;

// ---- the host: passes the value, and only to exports whose type fits. Same calls for all three cases.
const INTS = [0, 1, 2, 3, -1];
const attempt = f => { try { return f(); } catch (e) { if (e instanceof WebAssembly.RuntimeError || e instanceof RangeError) return 'trap'; throw e; } };
function calls(x, names, args, types) { // types: of a previous run with real GC objects, TypeError means that the host refuses to pass the value
  return names.map(n => types?.[n] === 'refused' ? 'refused' : INTS.map(i => attempt(() => { try { return x[n](...args, i, 1); } catch (e) { if (e instanceof TypeError) return 'refused'; throw e; } })));
}
const comparable = v => typeof v === 'number' || typeof v === 'bigint' || typeof v === 'string';
const BLOCK = flat(LIST, VALUE, 4, true), object = gcObject(LIST, VALUE);
/** 'invalid', 'rejected', 'refused' or 'equal', anything else is a hole */
function examine(wasm) {
  if (!WebAssembly.validate(wasm)) return 'invalid';
  let low; try { low = lower(wasm, { schemas: [LIST.schema] }); } catch (e) { if (/^gcview:/.test(e.message) && !/internal/.test(e.message)) return 'rejected'; return `error: ${e.message}`; }
  const module = new WebAssembly.Module(wasm), names = WebAssembly.Module.exports(module).filter(e => e.kind === 'function').map(e => e.name);
  let real; try { real = new WebAssembly.Instance(module).exports; } catch { return 'refused'; } // imports, or a trap at the start
  const want = calls(real, names, [object]), results = [[0xee, 65536 - BLOCK.length & ~7], [0x01, 1024]].map(([fill, at]) => {
    const x = run(low), memory = new Uint8Array(x.blocks.buffer); memory.fill(fill); memory.set(BLOCK, at);
    return names.map((n, k) => want[k].includes('refused') ? want[k] : calls(x, [n], root(LIST, x.blocks.buffer, at, 4))[0]);
  });
  let compared = 0;
  for (let k = 0; k < names.length; k++) for (let i = 0; i < INTS.length; i++) {
    const w = want[k][i], [a, b] = results.map(r => r[k][i]);
    if (w === 'refused' || !comparable(w)) continue;                                  // returns a reference: nothing to compare
    compared++; if (!(Object.is(a, w) && Object.is(b, w))) return `${names[k]}(${INTS[i]}) = ${a} or ${b}, with real GC ${w}`;
  }
  return compared ? 'equal' : 'refused';
}

// ---- random changes: of the text (names and instructions of the same kind, or moved ones), and of single bytes
function change(rnd) {
  if (rnd(3)) {
    const t = SOUP.match(/"[^"]*"|[()]|[^\s()"]+/g), from = t.indexOf('$inc', t.indexOf('memory')), at = () => from + rnd(t.length - from);
    for (let n = 1 + rnd(3); n--;) {
      const k = at(), same = x => x[0] === '$' ? '$' : /^-?\d/.test(x) ? '0' : /^(local|struct|array|br|call|return_call|ref|i32)/.exec(x)?.[0] ?? x, kind = same(t[k]);
      if (rnd(3) || /[()]/.test(t[k])) { const c = t.map((_, i) => i).filter(i => same(t[i]) === kind); t[k] = t[c[rnd(c.length)]]; }
      else if (rnd(2)) t.splice(k, 1 + rnd(2)); else { const s = at(), l = 1 + rnd(4); t.splice(k, rnd(2) * l, ...t.slice(s, s + l)); }
    }
    try { return assemble(t.join(' ')); } catch { return null; }
  }
  const b = ORIGIN.slice(); for (let n = 1 + rnd(3); n--;) { const k = 8 + rnd(b.length - 8); b[k] = rnd(3) ? b[8 + rnd(b.length - 8)] : rnd(2) ? rnd(8) : rnd(256); }
  return b;
}
const ORIGIN = assemble(SOUP);

const [, , arg, seed, first] = process.argv;
if (arg === '--child') { // one line for each guest before it runs, so that the parent notices when it never ends
  const say = m => writeSync(1, JSON.stringify(m) + '\n'), end = performance.now() + +process.env.TIME;
  for (let n = +first; performance.now() < end; n++) {
    say({ n }); const id = seed * 1e6 + n, b = change(generator(id).rnd), result = b ? examine(b) : 'invalid'; say({ id, result });
  }
} else {
  assert.equal(examine(ORIGIN), 'equal', 'the origin itself');

  // 1. an integer as a reference, in different ways. All of these trap with real GC objects.
  const T = `${TYPES} (type $int (func (param i32) (result i32))) (type $make (func (param i32) (result (ref $r)))) (type $three (func (param i32 i32 i32) (result i32)))`;
  const read = '(func $read (param $r (ref $r)) (result i32) local.get $r struct.get $r 0)', TABLE = '(table 1 funcref)', go = body => `(func (export "go") (param $l (ref $l)) (param $i i32) (result i32) ${body})`;
  for (const [why, body, re = /only be called directly/] of [
    ['element segment', `${read} ${TABLE} (elem (i32.const 0) $read) ${go('local.get $i i32.const 0 call_indirect (type $int)')}`],
    ['ref.func', `${read} ${TABLE} (elem declare $read) ${go('i32.const 0 ref.func $read table.set local.get $i i32.const 0 call_indirect (type $int)')}`],
    ['initial value of a table', `${read} (table 1 funcref (ref.func $read)) ${go('local.get $i i32.const 0 call_indirect (type $int)')}`],
    ['result of a function', `(func $id (param i32) (result i32) local.get 0) ${TABLE} (elem (i32.const 0) $id) ${go('local.get $i i32.const 0 call_indirect (type $make) struct.get $r 0')}`],
    ['length of a list', `(func $at (param $s (ref $s)) (param $i i32) (result i32) local.get $s local.get $i array.get_u $s) ${TABLE} (elem (i32.const 0) $at) ${go('i32.const 0 i32.const -1 local.get $i i32.const 0 call_indirect (type $three)')}`],
    ['tail call', `${read} ${TABLE} (elem (i32.const 0) $read) ${go('local.get $i i32.const 0 return_call_indirect (type $int)')}`],
    ['function types which become equal', `(rec (type $x (func (param i32) (result i32))) (type $y (func))) ${TABLE} ${go('local.get $i i32.const 0 call_indirect (type $x)')}`, /rec group/],
    ['export with the name of the memory', '(func (export "blocks"))', /reserved/],
    ['enormous record', `(type $t0 (struct ${'(field i64)'.repeat(8)})) ${Array.from({ length: 10 }, (_, i) => `(type $t${i + 1} (struct ${`(field (ref $t${i}))`.repeat(8)}))`).join(' ')}`, /larger than any block/],
  ]) assert.throws(() => lower(assemble(`(module ${T} ${body})`)), re, why);
  console.log('known attacks: rejected');

  // 2. random changes. A changed guest may never end, and V8 can't always interrupt it, so they run in processes.
  const direct = process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href, seconds = direct ? +(arg ?? 5) : 5;
  const end = performance.now() + seconds * 1000, total = { invalid: 0, rejected: 0, refused: 0, equal: 0 }, holes = []; let endless = 0;
  const child = (seed, first) => new Promise((done, failed) => {
    const TIME = Math.max(0, end - performance.now()), p = spawn(process.execPath, [fileURLToPath(import.meta.url), '--child', seed, first], { env: { ...process.env, TIME }, stdio: ['ignore', 'pipe', 'inherit'] });
    let n = first - 1, killed = false, timer; const watch = ms => { clearTimeout(timer); timer = setTimeout(() => { killed = true; p.kill('SIGKILL'); }, ms); };
    watch(5000);                                                                       // starting takes longer
    createInterface({ input: p.stdout }).on('line', l => {
      const m = JSON.parse(l); if (m.n !== undefined) { n = m.n; watch(500); return; }
      if (m.result in total) total[m.result]++; else holes.push(m);
    });
    p.on('error', failed); p.on('close', code => { clearTimeout(timer); if (killed) { endless++; done(n + 1); } else if (code) failed(Error(`guest ${seed * 1e6 + n}: exit code ${code}`)); else done(null); });
  });
  await Promise.all(Array.from({ length: Math.min(4, availableParallelism()) }, async (_, k) => {
    for (let next = 0; next !== null && performance.now() < end;) next = await child((process.env.SEED ?? 0) * 4 + k + 1, next);
  }));
  for (const h of holes.slice(0, 10)) console.log('HOLE', h.id, h.result);
  console.log(`random changes: ${total.equal} guests equal to real GC in both surroundings, ${total.rejected} rejected, ${total.refused} refused by the host, ${total.invalid} invalid, ${endless} endless, ${holes.length} holes`);
  assert.equal(holes.length, 0); assert(total.equal > 20 * seconds, 'too few valid guests');
}
