// Runs the calls prepared by synth-test.mjs on an STM32F429 and compares the results there, without any library.
// The clock is the internal oscillator (16 MHz) used after reset: flash without wait states, so the numbers of cycles
// don't depend on the placement of the code.
#include <stdint.h>
#include <stddef.h>
#include "fns.h" // written by synth-test.mjs: FNS(F) is the list of functions, WIDE has a bit for each one with a 64 bit result

extern uint8_t blocks[] __asm__("__synth_wasm_data_1");
#define DECLARE(f) void w_##f(void);
#define POINTER(f) w_##f,
#define NAME(f) #f,
FNS(DECLARE)
static void (*const fns[])(void) = {FNS(POINTER)};
static const char *const names[] = {FNS(NAME)};
static uint8_t mem0[65536] __attribute__((aligned(65536), section(".mem0,\"aw\",%nobits@")));
static uint32_t globals[64];

__asm__(".section .rodata\n.balign 8\ninput: .incbin \"input.bin\"\n.balign 4\nwant: .incbin \"want.bin\"\nwant_end:\n"
        ".balign 8\nbench: .incbin \"bench.bin\"\nbench_end:\n.text\n");
extern const uint8_t input[], bench[], bench_end[];
extern const uint32_t want[][3], want_end[][3]; // low and high word of the result, 1 for a trap

#define REG(a) (*(volatile uint32_t *)(a))
#define CYCLES REG(0xE0001004)
#define CFSR REG(0xE000ED28)

void *memcpy(void *to, const void *from, size_t n) {
  uint8_t *t = to; const uint8_t *f = from;
  if (!(((uintptr_t)t | (uintptr_t)f) & 3)) for (; n >= 4; n -= 4, t += 4, f += 4) *(uint32_t *)t = *(const uint32_t *)f;
  while (n--) *t++ = *f++;
  return to;
}
void *memset(void *to, int v, size_t n) { for (uint8_t *t = to; n--;) *t++ = v; return to; }

static int semihosting(int op, const void *arg) {
  register int r0 __asm__("r0") = op; register const void *r1 __asm__("r1") = arg;
  __asm__ volatile("bkpt 0xab" : "+r"(r0) : "r"(r1) : "memory"); return r0;
}
static char line[256]; static unsigned used;
static void text(const char *s) { while (*s && used < sizeof line - 1) line[used++] = *s++; line[used] = 0; }
static void number(uint32_t v, unsigned base) {
  char b[12]; int i = 11; b[i] = 0;
  do b[--i] = "0123456789abcdef"[v % base]; while (v /= base);
  text(b + i);
}
static void flush(void) { text("\n"); semihosting(4, line); used = 0; }
static void finish(uint32_t code) { uint32_t a[2] = {0x20026, code}; for (;;) semihosting(0x20, a); }

// R11/R10/R9 as in synth's embedder-abi-relocatable-arm.md. After a fault the handler continues at `recover`.
struct regs { uint32_t a[4], fn, mem, size, globals, lo, hi, fault; } r;
uint32_t resume;
__attribute__((naked, noinline)) static void enter(struct regs *p) {
  __asm__ volatile("push {r0,r4-r11,lr}\n ldr r12,=resume\n str sp,[r12]\n mov r12,r0\n ldr r11,[r12,#20]\n ldr r10,[r12,#24]\n ldr r9,[r12,#28]\n"
    "ldm r12,{r0,r1,r2,r3}\n ldr r12,[r12,#16]\n blx r12\n pop {r3,r4-r11,lr}\n str r0,[r3,#32]\n str r1,[r3,#36]\n bx lr\n"
    ".thumb_func\nrecover: pop {r3,r4-r11,lr}\n movs r0,#1\n str r0,[r3,#40]\n bx lr\n .ltorg\n");
}
void lost(void) { text("fault in the harness, CFSR "); number(CFSR, 16); flush(); finish(2); }
__attribute__((naked)) void fault(void) {
  __asm__("ldr r0,=resume\n ldr r0,[r0]\n cbz r0,1f\n subs r0,#32\n mov sp,r0\n ldr r1,=recover\n bic r1,#1\n str r1,[r0,#24]\n"
    "mov r1,#0x01000000\n str r1,[r0,#28]\n mvn lr,#6\n bx lr\n1: b lost\n .ltorg\n");
}

enum { OK, TRAP, FAULT };
static int call(uint32_t f, const uint32_t *a) {
  for (int i = 0; i < 4; i++) r.a[i] = a[i];
  r.fn = (uint32_t)fns[f]; r.mem = (uint32_t)mem0; r.size = 65536; r.globals = (uint32_t)globals; r.fault = 0;
  enter(&r); resume = 0;
  if (!r.fault) return OK;
  uint32_t cause = CFSR; CFSR = cause; REG(0xE000ED2C) = REG(0xE000ED2C);
  return cause == 0x10000 ? TRAP : FAULT; // a trap is the undefined instruction `udf`
}

#if SUITE_readings || SUITE_samples
// the same in C, for 32 bit indexes and aligned data
struct list { uint32_t delta, length; };
struct reading { struct list sensor; uint64_t time; float temp; uint8_t door; struct list samples; };
#define DATA(l) ((const void *)((const uint8_t *)&(l) + (l).delta))
#define CHECK(i, n) if ((i) >= (n)) __builtin_trap()
#define NATIVE __attribute__((noinline)) static uint32_t
#if SUITE_readings
typedef struct reading item;
NATIVE n_count(const struct reading *d, uint32_t n) { return n; }
NATIVE n_sum_samples(const struct reading *d, uint32_t n) {
  uint32_t sum = 0;
  for (uint32_t i = 0; i < n; i++) { const uint16_t *s = DATA(d[i].samples); for (uint32_t j = 0; j < d[i].samples.length; j++) sum += s[j]; }
  return sum;
}
NATIVE n_hottest(const struct reading *d, uint32_t n) {
  int32_t best = -1; float max = 0;
  for (uint32_t i = 0; i < n; i++) if (best < 0 || d[i].temp > max) { max = d[i].temp; best = i; }
  return best;
}
NATIVE n_name_len(const struct reading *d, uint32_t n, uint32_t i) { CHECK(i, n); return d[i].sensor.length; }
NATIVE n_name_byte(const struct reading *d, uint32_t n, uint32_t i, uint32_t j) { CHECK(i, n); CHECK(j, d[i].sensor.length); return ((const uint8_t *)DATA(d[i].sensor))[j]; }
NATIVE n_time(const struct reading *d, uint32_t n, uint32_t i) { CHECK(i, n); return d[i].time; }
NATIVE n_door(const struct reading *d, uint32_t n, uint32_t i) { CHECK(i, n); return d[i].door; }
static const uint32_t which[] = {1, 1, 1, 1, 1, 1, 1}; // element to look at
#else
struct event {
  uint8_t kind;
  union { struct { uint32_t id; float value; uint8_t level; } crossing; uint8_t checks; struct list message; uint64_t time; };
};
struct sample { uint32_t id; struct event event; struct { uint8_t some; struct list text; } comment; float position[3]; };
typedef struct sample item;
static uint32_t bits(float f) { union { float f; uint32_t u; } v = {f}; return v.u; }
NATIVE n_kind(const item *d, uint32_t n, uint32_t i) { CHECK(i, n); return d[i].event.kind; }
static inline uint32_t event(const item *d, uint32_t n, uint32_t i) {
  CHECK(i, n); const struct event *e = &d[i].event;
  switch (e->kind) {
    case 0: return (e->crossing.id * 31 + bits(e->crossing.value)) * 31 + e->crossing.level;
    case 1: return e->checks + 1000;
    case 2: return e->message.length + 2000;
    case 3: return (uint32_t)(e->time >> 32) * 31 + (uint32_t)e->time;
    case 4: return 4000;
    default: __builtin_trap();
  }
}
NATIVE n_event(const item *d, uint32_t n, uint32_t i) { return event(d, n, i); }
NATIVE n_comment_len(const item *d, uint32_t n, uint32_t i) { CHECK(i, n); return d[i].comment.some == 1 ? d[i].comment.text.length : -1; }
NATIVE n_message_byte(const item *d, uint32_t n, uint32_t i, uint32_t j) {
  CHECK(i, n); const struct event *e = &d[i].event; if (e->kind != 2) __builtin_trap();
  CHECK(j, e->message.length); return ((const uint8_t *)DATA(e->message))[j];
}
NATIVE n_time(const item *d, uint32_t n, uint32_t i) { CHECK(i, n); if (d[i].event.kind != 3) __builtin_trap(); return d[i].event.time; }
NATIVE n_position(const item *d, uint32_t n, uint32_t i, uint32_t j) { CHECK(i, n); CHECK(j, 3); return bits(d[i].position[j]); }
NATIVE n_all(const item *d, uint32_t n) { uint32_t sum = 0; for (uint32_t i = 0; i < n; i++) sum += event(d, n, i); return sum; }
#define n_table n_event
#define n_test n_event
#define n_on_cast n_event
#define n_on_fail n_event
static const uint32_t which[] = {2, 2, 2, 2, 2, 0, 0, 2, 1, 0}; // the event of sample 0 is a message, and a time in sample 2
#endif
typedef uint32_t native(const item *, uint32_t, uint32_t, uint32_t);
#define SAME(f) (native *)n_##f,

static int measure(void) {
  native *const same[] = {FNS(SAME)};
  const uint32_t *head = (const uint32_t *)bench; // address and length of the list, size of the block
  uint32_t a[4] = {head[0], head[1], 1, 2}, size = head[2], best = ~0u; int bad = 0;
  for (int i = 0; i < 3; i++) { uint32_t t = CYCLES; memcpy(blocks, head + 4, size); t = CYCLES - t; if (t < best) best = t; }
  text("bench copy "); number(size, 10); text(" bytes "); number(best, 10); flush();
  for (unsigned f = 0; f < sizeof same / sizeof *same; f++) {
    uint32_t wasm = ~0u, c = ~0u, result = 0; a[2] = which[f];
    for (int i = 0; i < 3; i++) {
      if (call(f, a)) bad++;
      uint32_t t = CYCLES; enter(&r); t = CYCLES - t; resume = 0; if (t < wasm) wasm = t;
      native *volatile fn = same[f];
      t = CYCLES; result = fn((const item *)(blocks + a[0]), a[1], a[2], a[3]); t = CYCLES - t; if (t < c) c = t;
    }
    bad += result != r.lo;
    text("bench "); text(names[f]); text(" wasm "); number(wasm, 10); text(" C "); number(c, 10); flush();
  }
  return bad;
}
#else
static int measure(void) { return 1; }
#endif

extern uint32_t bss_start[], bss_end[];
__attribute__((noreturn)) void reset(void) {
  REG(0xE000ED88) |= 0xf << 20;       // FPU on
  REG(0xE000EF34) = 0;                // no FPU registers in exception frames
  __asm__ volatile("dsb\n isb");
  for (uint32_t *p = bss_start; p < bss_end; p++) *p = 0;
  REG(0xE000EDFC) |= 1 << 24; CYCLES = 0; REG(0xE0001000) |= 1; // cycle counter
  const uint32_t *p = (const uint32_t *)input; uint32_t calls = 0, traps = 0, bad = 0;
  while (*p != 0xffffffff) {
    uint32_t at = *p++, len = *p++; memset(blocks, 0xee, 65536); memcpy(blocks + at, p, len); p += (len + 3) / 4;
    for (uint32_t n = *p++; n--; p += 5, calls++) {
      int s = call(p[0], p + 1); const uint32_t *w = want[calls];
      traps += s == TRAP;
      if (s == FAULT || (s == TRAP) != w[2] || (s == OK && (r.lo != w[0] || (WIDE >> p[0] & 1 && r.hi != w[1])))) {
        if (bad++ < 5) {
          text("  call "); number(calls, 10); text(" "); text(names[p[0]]); text(s == OK ? " = " : s == TRAP ? " trap " : " fault "); number(r.lo, 16);
          text(", expected "); text(w[2] ? "trap " : ""); number(w[0], 16); flush();
        }
      }
    }
  }
  if (calls != (uint32_t)(want_end - want)) bad++;
  if (bench_end != bench) bad += measure();
  text("done calls "); number(calls, 10); text(" traps "); number(traps, 10); text(" differences "); number(bad, 10); flush();
  finish(bad != 0);
  __builtin_unreachable();
}
__attribute__((section(".vectors"), used)) static void (*const vectors[16])(void) = {
  (void (*)(void))0x20030000, reset, fault, fault, fault, fault, fault};
