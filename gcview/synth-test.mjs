// node synth-test.mjs [suite]..: runs guests, lowered and compiled by synth, in QEMU and compares them with V8. The suites are
// `readings` (consumer.wat), `samples` (variants.wat), and `random`: generated guests for blocks of random types.
// Needs synth (or $SYNTH), arm-linux-gnueabihf-{gcc,objcopy} and qemu-arm. Emulated only, not the board: the harness
// is a Linux program, so QEMU runs an A-profile CPU, which has the same Thumb-2 instructions.
// BOARD=1 node synth-test.mjs : the same calls on an STM32F429I-DISC1 instead (needs probe-rs). This OVERWRITES its firmware!
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { execFileSync, spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { assemble } from './wat.mjs';
import { lower, viewTypes, layouts, verifyBlock, checkBlock, descriptor } from './gcview.mjs';
import * as values from './values.mjs';

const SYNTH = process.env.SYNTH ?? 'synth', CPU = process.env.QEMU_CPU ?? 'max', BOARD = !!process.env.BOARD;
const wat = readFileSync(new URL('consumer.wat', import.meta.url), 'utf8'), gc = assemble(wat), types = viewTypes(gc), READINGS = 3;
const TYPES = wat.slice(wat.indexOf('(type $string'), wat.indexOf('(memory 1)'));
const run = b => new WebAssembly.Instance(new WebAssembly.Module(b)).exports;
const attempt = f => { try { return BigInt.asUintN(64, BigInt(f())); } catch (e) { if (e instanceof WebAssembly.RuntimeError) return 'trap'; throw e; } };
let seed = 7; const rnd = n => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);

const reading = small => [Array.from({ length: rnd(small ? 4 : 12) }, () => rnd(128)), rnd(1 << 24) * 1000003, rnd(20000) / 8 - 1000, rnd(2), Array.from({ length: rnd(small ? 3 : 20) }, () => rnd(65536))];
function flat(value, index, pad) { // like test.mjs
  const lay = layouts(types, index), buf = new Uint8Array(1 << 16), dv = new DataView(buf.buffer); let end = lay[READINGS].size;
  const wr = (p, v) => index === 1 ? dv.setUint8(p, v) : index === 2 ? dv.setUint16(p, v, true) : dv.setUint32(p, v, true);
  const go = (t, v, p) => {
    switch (t.num) { case 0x78: return dv.setUint8(p, v); case 0x77: return dv.setUint16(p, v, true); case 0x7e: return dv.setBigUint64(p, BigInt(v), true); case 0x7d: return dv.setFloat32(p, v, true); }
    const i = t.ht.idx, d = types[i];
    if (d.kind === 'struct') return d.fields.forEach((f, k) => go(f.type, v[k], p + lay[i].offsets[k]));
    if (pad) end = Math.ceil(end / lay[i].elemAlign) * lay[i].elemAlign;
    const at = end; wr(p, at - p); wr(p + index, v.length); end += v.length * lay[i].stride;
    v.forEach((x, k) => go(d.elem.type, x, at + k * lay[i].stride));
  };
  go({ ht: { idx: READINGS } }, value, 0); return buf.slice(0, end);
}
function gcObject(value) {
  const c = [], names = ['$string', '$u16s', '$reading', '$readings'], num = { 0x78: 'i32', 0x77: 'i32', 0x7e: 'i64', 0x7d: 'f32' };
  const go = (t, v) => {
    if (t.num !== undefined) return c.push(`${num[t.num]}.const ${v}`);
    const d = types[t.ht.idx], n = names[t.ht.idx];
    if (d.kind === 'struct') { d.fields.forEach((f, i) => go(f.type, v[i])); c.push(`struct.new ${n}`); } else { v.forEach(x => go(d.elem.type, x)); c.push(`array.new_fixed ${n} ${v.length}`); }
  };
  go({ ht: { idx: READINGS } }, value);
  return run(assemble(`(module ${TYPES} (func (export "root") (result (ref $readings)) ${c.join(' ')}))`)).root();
}
function callList(v) {
  const o = [[0, 0, 0], [1, 0, 0], [2, 0, 0], [3, -1, 0]];
  for (let i = 0; i <= v.length; i++) { o.push([3, i, 0], [5, i, 0], [6, i, 0]); for (let j = 0; j <= (v[i]?.[0].length ?? 0); j++) o.push([4, i, j]); }
  return o;
}

// The embedder: R11/R10/R9 as in synth's embedder-abi-relocatable-arm.md, a trap (udf) becomes SIGILL.
const harness = ({ fns, wide }) => `
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
extern uint8_t blocks[] __asm__("__synth_wasm_data_1");
${fns.map(f => `extern void w_${f}(void);`).join('\n')}
static void (*const fns[])(void) = { ${fns.map(f => 'w_' + f).join(', ')} };
static uint8_t mem0[65536] __attribute__((aligned(65536))); static uint32_t globals[64];
struct regs { uint32_t a[4], fn, mem, size, globals, lo, hi; } r;
__attribute__((naked, noinline)) static void enter(struct regs *p) {
  __asm__ volatile("push {r0,r4-r11,lr}\\n mov r12,r0\\n ldr r11,[r12,#20]\\n ldr r10,[r12,#24]\\n ldr r9,[r12,#28]\\n"
    "ldm r12,{r0,r1,r2,r3}\\n ldr r12,[r12,#16]\\n blx r12\\n pop {r3,r4-r11,lr}\\n str r0,[r3,#32]\\n str r1,[r3,#36]\\n bx lr\\n");
}
static sigjmp_buf env; static void on(int s) { siglongjmp(env, s); }
static uint32_t rd(void) { uint32_t v = 0; if (fread(&v, 4, 1, stdin) != 1) return 0xffffffff; return v; }
int main(void) {
  signal(SIGILL, on); signal(SIGSEGV, on); signal(SIGBUS, on); signal(SIGTRAP, on);
  for (;;) {
    uint32_t at = rd(); if (at == 0xffffffff) return 0;
    uint32_t len = rd(); memset(blocks, 0xee, 65536); if (fread(blocks + at, 1, len, stdin) != len) return 2;
    for (uint32_t n = rd(); n--;) {
      uint32_t f = rd(); r.a[0] = rd(); r.a[1] = rd(); r.a[2] = rd(); r.a[3] = rd();
      r.fn = (uint32_t)(uintptr_t)fns[f]; r.mem = (uint32_t)(uintptr_t)mem0; r.size = 65536; r.globals = (uint32_t)(uintptr_t)globals;
      int s = sigsetjmp(env, 1);
      if (s) printf(s == SIGILL ? "trap\\n" : "signal %d\\n", s);
      else { enter(&r); printf("%08x%08x\\n", ${wide} >> f & 1 ? (unsigned)r.hi : 0u, (unsigned)r.lo); }
    }
  }
}`;

// The input and the expected results are in flash, the board compares them.
function onBoard(name, p, input, want, suite, measure) {
  const words = a => Buffer.from(new Uint32Array(a).buffer);
  writeFileSync(p('input.bin'), Buffer.concat([...input, words([0xffffffff])]));
  writeFileSync(p('want.bin'), words(want.flatMap(([w]) => w === 'trap' ? [0, 0, 1] : [Number(w & 0xffffffffn), Number(w >> 32n), 0])));
  let bench = Buffer.alloc(0);
  if (measure) { const b = suite.bench(); bench = Buffer.concat([words([...descriptor(b.buffer, 0, 4), b.length, 0]), b]); }
  writeFileSync(p('fns.h'), `#define SUITE_${suite.name} 1\n#define WIDE ${suite.wide}\n#define FNS(F) ${suite.fns.map(f => `F(${f})`).join(' ')}\n`);
  writeFileSync(p('bench.bin'), bench);
  const src = f => fileURLToPath(new URL('board/' + f, import.meta.url));
  execFileSync('arm-linux-gnueabihf-gcc', ['-nostdlib', '-static', '-no-pie', '-mthumb', '-mcpu=cortex-m4', '-mfpu=fpv4-sp-d16', '-mfloat-abi=hard', '-O2', '-ffreestanding',
    '-fno-tree-loop-distribute-patterns', '-fno-stack-protector', '-fno-pic', '-Wl,--build-id=none', '-I' + dir, '-Wa,-I' + dir, '-T', src('board.ld'), src('board.c'), p('m.o'), '-lgcc', '-o', p('board.elf')]);
  const q = spawnSync('probe-rs', ['run', '--chip', 'STM32F429ZITx', '--no-catch-hardfault', p('board.elf')], { encoding: 'utf8', timeout: 60000 });
  const done = q.stdout.match(/done calls (\d+) traps (\d+) differences (\d+)/), ok = done && +done[1] === want.length && done[3] === '0';
  console.log(`${name}: ` + (done ? `${done[1]} calls on the board (${done[2]} traps), ${done[3]} differences` : `no result from the board: ${q.error ?? q.stderr.slice(-600)}`));
  for (const l of q.stdout.split('\n')) if (/^ {2}call|^bench|harness/.test(l)) console.log('  ' + l.trim());
  return ok;
}

// ---- the suites: name, module, exports, which of them return 64 bits, WIT types, and the blocks with their calls
const I64 = (fns, ...names) => names.reduce((m, n) => m | 1 << fns.indexOf(n), 0);
const u32 = r => typeof r === 'bigint' ? r : r >>> 0;
// unverified data and references: has to trap where wasm traps
const wild = (l, k) => [l, [l[0], l[1] + 9], [65535, 4], [65536, 4], [0x7fffffff, 4], [0xfffffff8, 4], [0xffffffff, 4]][k];
const place = (b, pad) => pad ? Math.floor((65536 - b.length) / 8) * 8 : 65536 - b.length; // odd addresses if unaligned

const FN = ['count', 'sum_samples', 'hottest', 'name_len', 'name_byte', 'time', 'door'];
const readings = {
  name: 'readings', wasm: gc, fns: FN, wide: I64(FN, 'time'), schemas: [],
  bench: () => flat(Array.from({ length: 8 }, (_, i) => [[116, 101, 109, 112, 48 + i], 1e6 * i, 20 + i, i & 1, Array.from({ length: 12 }, (_, j) => i * 100 + j)]), 4, true), // 8 readings with 12 samples each
  fill({ index, pad, bounds, ref, add, real }) {
    for (let n = 0; n < 60; n++) {
      const v = Array.from({ length: rnd(index === 1 ? 4 : 9) }, () => reading(index === 1)), b = flat(v, index, pad);
      assert(verifyBlock(types, READINGS, b, 0, index, pad));
      const at = place(b, pad), list = callList(v), obj = gcObject(v);
      add(b, at, list.map(([f, i, j]) => [f, ...ref(b, at), i, j]), list.map(([f, i, j]) => attempt(() => u32(real[FN[f]](obj, i, j)))));
    }
    if (bounds === 'software') for (let n = 0; n < 200; n++) {
      const v = Array.from({ length: 1 + rnd(3) }, () => reading(true)), b = flat(v, index, pad); for (let k = 1 + rnd(3); k--;) b[rnd(b.length)] = rnd(256);
      const at = place(b, pad), bad = wild(ref(b, at), rnd(7));
      add(b, at, [[0, ...bad, 0, 0], ...(index === 4 ? [] : [[1, ...bad, 0, 0]]), [3, ...bad, 0, 0], [5, ...bad, 1, 0], [6, ...bad, 0, 0], [4, ...bad, 0, rnd(4)]]);
    }
  },
};

const SAMPLES = values.typed(Uint8Array.from([0x70, 0x72, 4, 0x79, 0x71, 5, 1, 0x72, 3, 0x79, 0x76, 0x6d, 3, 1, 0x6e, 2, 1, 0x73, 1, 0x77, 0, 0x6b, 0x73, 0x67, 0x76, 3]));
const VFN = ['kind', 'table', 'test', 'on_cast', 'on_fail', 'comment_len', 'message_byte', 'time', 'position', 'all'];
const samples = {
  name: 'samples', wasm: assemble(readFileSync(new URL('variants.wat', import.meta.url), 'utf8')), fns: VFN, wide: I64(VFN, 'time'), schemas: [SAMPLES.schema],
  bench: () => values.flat(SAMPLES, [[2, [109, 101, 115, 115, 97, 103, 101]], [0, [7, 1.5, 2]], [3, 123456789012], [1, 2], [4], [0, [8, -1, 0]], [2, []], [3, 5]].map((e, i) => [i, e, i & 1 ? [0] : [1, [111, 107]], [i, 0.5, -i]]), 4, true),
  fill({ index, pad, bounds, ref, add, real }) {
    const { rnd, randomValue } = values.generator(11), each = [0, 1, 2, 3, 4, 5, 7];
    for (let n = 0; n < 60;) {
      const v = [...randomValue(SAMPLES.node), ...(index === 1 ? [] : randomValue(SAMPLES.node))], b = values.flat(SAMPLES, v, index, pad); if (!b) continue; n++;
      assert(checkBlock(SAMPLES.schema, b, { index, aligned: pad }));
      const at = place(b, pad), obj = values.gcObject(SAMPLES, v), list = [[9, 0, 0], [5, -1, 0]];
      for (let i = 0; i <= v.length; i++) { // the last index is out of bounds
        list.push(...each.map(f => [f, i, 0]), ...[0, 1, 2, 3].map(j => [8, i, j]));
        for (let j = 0; j <= (v[i]?.[1][0] === 2 ? v[i][1][1].length : 0); j++) list.push([6, i, j]);
      }
      add(b, at, list.map(([f, i, j]) => [f, ...ref(b, at), i, j]), list.map(([f, i, j]) => attempt(() => u32(real[VFN[f]](obj, i, j)))));
    }
    if (bounds === 'software') for (let n = 0; n < 200; n++) {
      const v = [...randomValue(SAMPLES.node), randomValue(SAMPLES.node.element)], b = values.flat(SAMPLES, v, index, pad); if (!b) continue;
      for (let k = 1 + rnd(3); k--;) b[rnd(b.length)] = rnd(3) ? rnd(8) : rnd(256);
      const at = place(b, pad), bad = wild(ref(b, at), rnd(7));
      add(b, at, [...each.map(f => [f, ...bad, rnd(2), 0]), [6, ...bad, 0, rnd(4)], [8, ...bad, 0, rnd(4)]]);
    }
  },
};

// a new type for each call. The guest reads each part of the value, only verified blocks: otherwise this could take very long
const random = (g => ({
  name: 'random', count: +(process.env.TYPES ?? (BOARD ? 2 : 20)),
  next() {
    for (;;) {
      const t = values.typed(Uint8Array.from(g.randomType(3))), kinds = JSON.stringify(t.node); if (kinds.includes('"num":124')) continue; // no f64: synth needs an FPU with double precision for it
      const wasm = g.guest(t, '(memory 1)'), pick = { ...random, wasm, fns: ['digest'], wide: 0, schemas: [t.schema], type: Buffer.from(t.schema).toString('hex') };
      try { lower(wasm, pick); } catch (e) { assert.match(e.message, /ambiguous/); continue; }
      pick.fill = ({ index, pad, x, mem, add, real }) => {
        for (let n = 0; n < 30; n++) {
          const v = g.randomValue(t.node), b = values.flat(t, v, index, pad); if (!b) continue;
          const at = place(b, pad), call = b => { mem.fill(0xee); mem.set(b, at); const r = values.root(t, x.blocks.buffer, at, index); return [[0, ...r, 0, 0, 0].slice(0, 5)]; };
          add(b, at, call(b), [attempt(() => u32(real.digest(values.gcObject(t, v))))]);
          const c = b.slice(); for (let k = 1 + g.rnd(2); k--;) c[g.rnd(c.length)] = g.rnd(3) ? g.rnd(16) : g.rnd(256);
          if (checkBlock(t.schema, c, { index, aligned: pad })) add(c, at, call(c));
        }
      };
      return pick;
    }
  },
}))(values.generator(5));

const dir = process.env.WORK ?? join(tmpdir(), 'gcview-synth-test'); mkdirSync(dir, { recursive: true });
let failed = 0; const total = { calls: 0, traps: 0, runs: 0 };
function test(suite, bounds, index, pad) {
  const name = `${suite.name}${suite.type ? ' ' + suite.type : ''}, ${bounds}, index ${index}, ${pad ? 'aligned' : 'unaligned'}`, p = f => join(dir, f);
  const low = lower(suite.wasm, { index, aligned: pad, schemas: suite.schemas }); writeFileSync(p('m.wasm'), low); writeFileSync(p('h.c'), harness(suite));
  const s = spawnSync(SYNTH, ['compile', p('m.wasm'), '--target', 'cortex-m4f', '--relocatable', '--all-exports', '--safety-bounds', bounds, '-o', p('m.o')], { encoding: 'utf8' });
  const skipped = (s.stdout + s.stderr).match(/skipping function.*/g); if (s.status || skipped) { console.log(`${name}: synth failed\n${skipped?.join('\n') ?? s.stderr}`); return false; }
  execFileSync('arm-linux-gnueabihf-objcopy', ['-R', '.ARM.attributes', ...suite.fns.flatMap(f => ['--redefine-sym', `${f}=w_${f}`]), p('m.o')]);
  if (!BOARD) execFileSync('arm-linux-gnueabihf-gcc', ['-static', '-no-pie', '-mthumb', '-march=armv7-a+fp', '-O1', '-w', p('h.c'), p('m.o'), '-o', p('t')]);
  const x = run(low), mem = new Uint8Array(x.blocks.buffer), input = [], want = []; let unverified = 0;
  const ref = (b, at) => { mem.fill(0xee); mem.set(b, at); return descriptor(x.blocks.buffer, at, index); };
  const put = (...a) => input.push(Buffer.from(new Uint32Array(a).buffer));
  const add = (b, at, calls, expected) => { // expected: the results with real GC objects, if there are any
    mem.fill(0xee); mem.set(b, at); put(at, b.length); input.push(Buffer.from(b)); if (BOARD) input.push(Buffer.alloc(-b.length & 3)); put(calls.length); if (!expected) unverified += calls.length;
    calls.forEach(([f, ...a], k) => {
      put(f, ...a); const w = attempt(() => u32(x[suite.fns[f]](...a))); want.push([w, suite.fns[f], a]);
      if (expected) assert.equal(w, expected[k], `${name}: ${suite.fns[f]}(${a})`);
    });
  };
  suite.fill({ index, pad, bounds, x, mem, ref, add, real: run(suite.wasm) });
  const traps = want.filter(w => w[0] === 'trap').length; total.calls += want.length; total.traps += traps; total.runs++;
  if (BOARD) return onBoard(name, p, input, want, suite, suite.bench && index === 4 && pad);
  const q = spawnSync('qemu-arm', ['-cpu', CPU, p('t')], { input: Buffer.concat(input), maxBuffer: 1 << 28 }), got = q.stdout.toString().trim().split('\n');
  const bad = want.map((w, i) => [w, got[i] === undefined ? 'missing' : got[i].length === 16 ? BigInt('0x' + got[i]) : got[i]]).filter(([w, g]) => w[0] !== g);
  console.log(`${name}: ${want.length} calls (${unverified} on damaged data, ${traps} traps), ${bad.length} differences${q.status ? `, qemu ${q.status ?? q.signal} ${q.stderr}` : ''}`);
  for (const [w, g] of bad.slice(0, 5)) console.log(`  ${w[1]}(${w[2]}) = ${g}, expected ${w[0]}`);
  return !bad.length && !q.status;
}
const chosen = process.argv.slice(2), all = [readings, samples, random].filter(s => !chosen.length || chosen.includes(s.name)); assert(all.length, 'unknown suite');
for (const suite of all) for (const bounds of ['none', 'software']) for (const index of [1, 2, 4]) for (const pad of [true, false]) {
  if (!suite.next) { if (!test(suite, bounds, index, pad)) failed++; }
  else for (let n = 0; n < suite.count; n++) if (!test(suite.next(), bounds, index, pad)) failed++;
}
console.log(`${total.runs} programs, ${total.calls} calls, ${total.traps} of them trap, ${failed} programs failed`);
process.exit(failed ? 1 : 0);
