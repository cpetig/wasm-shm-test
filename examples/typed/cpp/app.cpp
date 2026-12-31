// Creates arguments in shared memory and looks at the results in place. This does and prints the
// same as ../main in Rust.
#include "app_cpp.h"
#include <cstdio>
#include <cstdlib>
#include <optional>
#include <string>
#include <vector>

namespace flat = wit::flat;
// not the struct for copying, which has the same name
using FlatReading = flat_types::test_typed_analysis::Reading;
using namespace test::shm::exchange;
using namespace test::typed::analysis;
using Kind = CallError::Kind;

// `assert` depends on NDEBUG
#define CHECK(condition)                                                                           \
  do {                                                                                             \
    if (!(condition)) {                                                                            \
      std::fprintf(stderr, "app.cpp:%d: failed: %s\n", __LINE__, #condition);                      \
      std::exit(1);                                                                                \
    }                                                                                              \
  } while (false)

template <class T> static T ok(Expected<T> value, int line = __builtin_LINE()) {
  if (!value.has_value()) {
    std::fprintf(stderr, "app.cpp:%d: error %d (%u)\n", line, static_cast<int>(value.error().kind),
                 static_cast<unsigned>(value.error().value));
    std::exit(1);
  }
  return std::move(*value);
}

static void fill(flat::Writer &w, FlatReading &r, uint32_t id, std::string_view name,
                 std::vector<float> samples, std::optional<std::string_view> comment) {
  r.id = id;
  w.Set(r.name, name);
  w.Copy(r.samples, samples);
  if (comment)
    w.Set(r.comment.emplace(), *comment);
}

/// Can the owner write to this buffer?
static std::expected<void, Error> write_attach(const MemoryBlock &block) {
  auto area = block.Attach(AttachOptions::kWrite);
  if (!area.has_value())
    return std::unexpected<Error>(area.error());
  (void)area->addr.into_handle();
  block.Detach(0);
  return {};
}

static bool busy(const Buffer &buffer) {
  auto result = write_attach(buffer.get());
  return !result.has_value() && result.error() == Error::kBusy;
}

static bool available(const Buffer &buffer) { return write_attach(buffer.get()).has_value(); }

// only wasm: natively there isn't any memory which the host attaches to
static size_t memory_pages() {
#ifdef __wasm__
  return __builtin_wasm_memory_size(0);
#else
  return 0;
#endif
}

int main() {
  Buffer arguments(4096);
  auto readings = ok(arguments.Fill<flat::List<FlatReading>>([](flat::Writer &w, auto &list) {
    FlatReading *r = w.Allocate(list, 3);
    if (r == nullptr)
      return false;
    fill(w, r[0], 1, "low", {1.0f, 2.0f, 3.0f}, {});
    fill(w, r[1], 2, "high", {10.0f, 20.0f}, "suspicious");
    fill(w, r[2], 3, "higher", {30.0f}, {});
    return true;
  }));

  CHECK(Version() == 1);
  CHECK(Count(readings) == 3);
  std::puts("ok: the callee sees 3 readings");

  Buffer buffer(1024);
  {
    auto summary = ok(Summarize(readings, 5.0f, buffer));
    {
      auto access = ok(summary.Read());
      CHECK(access->has_value());
      std::string lines;
      for (const flat::String &line : access->value())
        lines += (lines.empty() ? "\"" : ", \"") + std::string(line.view()) + "\"";
      CHECK(lines == "\"2: high = 15 (suspicious)\", \"3: higher = 30 (-)\"");
      std::printf("ok: summary [%s]\n", lines.c_str());
    }
    // the result leases the buffer, it can be written again once the result is gone
    CHECK(busy(buffer));
    auto read_only = write_attach(summary.get());
    CHECK(!read_only.has_value() && read_only.error() == Error::kReadOnly);
    std::optional copy = summary.Clone();
    std::optional original = std::move(summary);
    original.reset();
    CHECK(busy(buffer));
    copy.reset();
    CHECK(available(buffer));
  }
  CHECK(ok(ok(Summarize(readings, 25.0f, buffer)).Read())->value().size() == 1);
  std::puts("ok: buffer locked by the result, and reused afterwards");

  // an error of the interface travels inside of the block
  {
    auto empty = ok(Buffer(256).Fill<flat::List<FlatReading>>([](flat::Writer &w, auto &list) {
      FlatReading *r = w.Allocate(list, 1);
      if (r != nullptr)
        fill(w, *r, 4, "empty", {}, {});
      return r != nullptr;
    }));
    auto failed = ok(Summarize(empty, 0.0f, buffer));
    auto access = ok(failed.Read());
    CHECK(!access->has_value() && access->error().view() == "empty");
  }
  std::puts("ok: result::err");

  // too small buffers: the callee uses a larger one of its own ...
  Buffer small(16);
  {
    auto summary = ok(Summarize(readings, 0.0f, small));
    CHECK(ok(summary.Read())->value().size() == 3);
    CHECK(available(small)); // not used
  }
  std::puts("ok: result doesn't fit, returned in a different block");
  // ... or tells the size
  auto overflow = Ramp(20000, 0.5f, small).get();
  CHECK(!overflow.has_value() && overflow.error().kind == Kind::kOverflow);
  const uint32_t required = overflow.error().value;
  auto too_small = small.Fill<flat::List<float>>(
      [](flat::Writer &w, auto &list) { return w.Copy(list, std::vector<float>(9)); });
  CHECK(!too_small.has_value() && too_small.error().kind == Kind::kTooSmall);
  std::printf("ok: overflow, %u bytes needed\n", static_cast<unsigned>(required));

  // large enough to get attached instead of copied, async
  Buffer large(required);
  auto ramp = ok(Ramp(20000, 0.5f, large).get());
  {
    auto samples = ok(ramp.Read());
    CHECK(samples->size() == 20000 && (*samples)[19999] == 9999.5f);
  }
  std::puts("ok: async function returned 20000 samples");

  // methods, and passing a result on as an argument without touching it
  Buffer total(200000);
  {
    Accumulator accumulator;
    CHECK(ok(ok(accumulator.Latest(small)).Read())->empty());
    accumulator.Add(ramp);
    accumulator.Add(ramp);
    CHECK(ok(ok(accumulator.Samples(total)).Read())->size() == 40000);
    std::puts("ok: result forwarded to a method");

    // the callee kept its argument: it returns the same storage, which is still locked
    Buffer own(64);
    accumulator.Add(ok(own.Fill<flat::List<float>>([](flat::Writer &w, auto &list) {
      return w.Copy(list, std::vector<float>{1.0f, 2.0f});
    })));
    CHECK(busy(own));
    Buffer unused(16);
    std::optional latest = ok(accumulator.Latest(unused));
    {
      auto samples = ok(latest->Read());
      CHECK(samples->size() == 2 && (*samples)[0] == 1.0f && (*samples)[1] == 2.0f);
    }
    {
      Accumulator last = std::move(accumulator);
    }
    CHECK(busy(own));
    latest.reset();
    CHECK(available(own));
  }
  std::puts("ok: argument kept and returned without a copy, free after the last lease");

  // caller and callee also agree on a less aligned part of a block
  {
    MemoryBlock block(8192);
    auto part = block.CreatePartition(4, 1000, AttachOptions::kWrite);
    CHECK(part.has_value() && part->Layout().alignment == 4);
    auto samples = ok(Buffer(std::move(*part)).Fill<flat::List<float>>([](flat::Writer &w, auto &list) {
      return w.Copy(list, std::vector<float>(9, 1.0f));
    }));
    Accumulator accumulator;
    accumulator.Add(samples);
    CHECK(ok(samples.Read())->size() == 9);
  }
  std::puts("ok: partition with an alignment of 4");

  // the host reuses storage after detach, so memory doesn't grow with the number of calls
  {
    Accumulator accumulator;
    accumulator.Add(ramp);
    accumulator.Add(ramp);
    const size_t pages = memory_pages();
    for (int i = 0; i < 1000; ++i)
      CHECK(ok(ok(accumulator.Samples(total)).Read())->size() == 40000);
    CHECK(memory_pages() == pages);
  }
  std::puts("ok: 1000 calls without growing memory");

  std::puts("typed example passed");
}
