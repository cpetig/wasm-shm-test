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
using FlatEvent = flat_types::test_typed_analysis::Event;
using FlatChecks = flat_types::test_typed_analysis::Checks;
using FlatLevel = flat_types::test_typed_analysis::Level;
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

/// one line for all events
static std::string describe(const Owned<flat::List<FlatEvent>> &block) {
  auto events = ok(block.Read());
  std::string result;
  for (const FlatEvent &event : *events) {
    char text[64] = "end";
    if (auto *crossing = event.get_crossing()) {
      const auto &[position, value, level] = *crossing;
      const char *name = level == FlatLevel::kInfo      ? "info"
                         : level == FlatLevel::kWarning ? "warning"
                                                        : "alarm";
      std::snprintf(text, sizeof(text), "%g at %u (%s)", static_cast<double>(value),
                    static_cast<unsigned>(position), name);
    } else if (auto *checks = event.get_quiet()) {
      std::snprintf(text, sizeof(text), "quiet (%d%d)",
                    (*checks & FlatChecks::kRising) == FlatChecks::kRising,
                    (*checks & FlatChecks::kFalling) == FlatChecks::kFalling);
    } else if (auto *message = event.get_message()) {
      std::snprintf(text, sizeof(text), "%.*s", static_cast<int>(message->size()),
                    message->view().data());
    } else {
      CHECK(event.which() == FlatEvent::Case::kEnd);
    }
    result.append(result.empty() ? "" : ", ").append(text);
  }
  return result;
}

/// an argument of a constructor
static Accumulator start(std::vector<float> samples) {
  return Accumulator(ok(Buffer(64).Fill<flat::List<float>>(
      [&](flat::Writer &w, auto &list) { return w.Copy(list, samples); })));
}

/// a function which doesn't belong to an interface, and a constructor
static void other_functions() {
  Pool pool(64);
  auto words = ok(Buffer(64).Fill<flat::List<flat::String>>([](flat::Writer &w, auto &list) {
    flat::String *word = w.Allocate(list, 2);
    return word != nullptr && w.Set(word[0], "function") && w.Set(word[1], "of the world");
  }));
  {
    auto text = ok(::app::Join(words, pool));
    std::printf("ok: %s\n", std::string(ok(text.Read())->view()).c_str());
  }
  Accumulator started = start({1, 2, 3});
  CHECK(ok(ok(started.Samples(pool)).Read())->size() == 3);
}

/// a map, and lists with a fixed length
static void tables() {
  // a `map` has the same layout as a list of tuples
  using FlatTables = flat::List<flat::Tuple<flat::String, flat_types::test_typed_analysis::Table>>;
  auto block = ok(Buffer(1024).Fill<FlatTables>([](flat::Writer &w, auto &list) {
    auto *entry = w.Allocate(list, 2);
    if (entry == nullptr)
      return false;
    for (auto [text, first] : {std::pair("small", 1.0f), std::pair("large", 100.0f)}) {
      auto &[name, table] = *entry++;
      w.Set(name, text);
      for (float &value : table.rows[0])
        value = first;
      table.rows[1][0] = first;
      table.rows[1][1] = 0.5f;
      w.Set(table.labels[0], "a");
      w.Set(table.labels[1], text);
    }
    return true;
  }));
  Pool pool(256);
  auto result = ok(Sums(block, pool));
  auto access = ok(result.Read());
  const char *separator = "ok: sums ";
  for (const auto &[name, value] : *access) {
    const auto &[sums, labels] = value;
    std::printf("%s%s %g %g %s", separator, std::string(name.view()).c_str(),
                static_cast<double>(sums[0]), static_cast<double>(sums[1]),
                std::string(labels.view()).c_str());
    separator = ", ";
  }
  std::puts("");
}

/// calls which have to wait in the callee, while it uses the memory
static Block<flat::String> text(std::string_view text) {
  return ok(Buffer(64).Fill<flat::String>([&](flat::Writer &w, auto &s) { return w.Set(s, text); }));
}

static wit::Task<void> write_parts(wit::StreamWriter<Lease> words, wit::FutureWriter<Lease> last) {
  for (auto word : {"a stream", "and a future"}) {
    std::vector<Lease> blocks;
    blocks.push_back(text(word).into_lease());
    co_await words.write(std::move(blocks));
  }
  { auto done = std::move(words); } // the end of the stream
  CHECK(co_await last.write(text("in a tuple").into_lease()));
}

// streams and futures inside of other types, each of their elements is a block
static wit::Task<void> nested() {
  using Parts = std::tuple<Stream<flat::String>, std::optional<Future<flat::String>>>;
  Pool pool(64);
  {
    auto [words, reader] = wit::stream_new<Lease>();
    auto [last, last_reader] = wit::future_new<Lease>();
    auto call = Gather(Parts(std::move(reader), std::move(last_reader)), pool);
    co_await write_parts(std::move(words), std::move(last));
    auto result = ok(co_await call);
    auto all = ok(result.Read());
    std::printf("ok: %.*s\n", static_cast<int>(all->size()), all->view().data());
  }

  // without the optional future
  {
    auto [words, reader] = wit::stream_new<Lease>();
    { auto done = std::move(words); }
    auto result = ok(co_await Gather(Parts(std::move(reader), std::nullopt), pool));
    CHECK(ok(result.Read())->empty());
  }

  // the callee writes the value after it returned
  {
    auto [count, later] = co_await Delayed(text("later"));
    auto block = co_await later.Get();
    auto value = ok(block.Read());
    std::printf("ok: %u bytes %.*s\n", static_cast<unsigned>(count),
                static_cast<int>(value->size()), value->view().data());
  }
  // not interested
  co_await Delayed(text("ignored"));
}

static wit::Task<void> waiting() {
  Buffer storage(64);
  Pool pool(1024);
  {
    auto samples = ok(storage.Fill<flat::List<float>>([](flat::Writer &w, auto &list) {
      return w.Copy(list, std::vector<float>{1, 2, 5, 1, 3});
    }));
    const Checks both = Checks::kRising | Checks::kFalling;
    {
      auto [limit, reader] = wit::future_new<float>();
      auto call = Watch(samples, std::move(reader), both, pool);
      CHECK(!call.done());
      CHECK(co_await limit.write(2.5f));
      auto result = ok(co_await call);
      std::printf("ok: waited for %s\n", describe(result).c_str());
    }

    // give up, then all of the memory has to be available again
    {
      auto [limit, reader] = wit::future_new<float>();
      {
        auto call = Watch(samples, std::move(reader), both, pool);
        CHECK(!call.done());
      }
      CHECK(!co_await limit.write(2.5f));
    }
    {
      auto [limit, reader] = wit::future_new<float>();
      auto written = limit.write(9.0f);
      auto result = ok(co_await Watch(samples, std::move(reader), Checks::kFalling, pool));
      CHECK(co_await written);
      std::printf("ok: cancelled, then %s\n", describe(result).c_str());
    }

    // the callee doesn't start yet: give up one of the calls, and finish the other one
    {
      Pause(true);
      auto [other_limit, other_reader] = wit::future_new<float>();
      auto [limit, reader] = wit::future_new<float>();
      auto call = Watch(samples, std::move(reader), Checks::kRising, pool);
      CHECK(!call.done());
      {
        auto other = Watch(samples, std::move(other_reader), both, pool);
        CHECK(!other.done());
      }
      CHECK(!co_await other_limit.write(0));
      Pause(false);
      CHECK(co_await limit.write(3.0f));
      auto result = ok(co_await call);
      std::printf("ok: delayed, then %s\n", describe(result).c_str());
    }
  }
  CHECK(available(storage));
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

  // the callee fills in a buffer of this pool, it returns when the result is destroyed
  Pool pool(1024);
  auto lines = [](const auto &summary) {
    auto access = ok(summary.Read());
    CHECK(access->has_value());
    std::string lines;
    for (const flat::String &line : access->value())
      lines += (lines.empty() ? "\"" : ", \"") + std::string(line.view()) + "\"";
    return lines;
  };
  {
    std::optional summary = ok(Summarize(readings, 5.0f, pool));
    const std::string expected = lines(*summary);
    CHECK(expected == "\"2: high = 15 (suspicious)\", \"3: higher = 30 (-)\"");
    std::printf("ok: summary [%s]\n", expected.c_str());

    // the memory of the result isn't used again before the last lease is destroyed
    auto lease = ok(summary->Lease());
    summary.reset();
    CHECK(pool.size() == 1);
    auto again = ok(Summarize(readings, 25.0f, pool));
    CHECK(ok(again.Read())->value().size() == 1);
    CHECK(lines(lease.Clone()) == expected);
  }
  for (int i = 0; i < 3; ++i)
    ok(Summarize(readings, 25.0f, pool));
  CHECK(pool.size() == 2);
  std::puts("ok: results share two buffers");

  // an error of the interface travels inside of the block
  {
    auto empty = ok(Buffer(256).Fill<flat::List<FlatReading>>([](flat::Writer &w, auto &list) {
      FlatReading *r = w.Allocate(list, 1);
      if (r != nullptr)
        fill(w, *r, 4, "empty", {}, {});
      return r != nullptr;
    }));
    auto failed = ok(Summarize(empty, 0.0f, pool));
    auto access = ok(failed.Read());
    CHECK(!access->has_value() && access->error().view() == "empty");
  }
  std::puts("ok: result::err");

  // too small buffers: the callee returns a larger one of its own, this belongs to our pool now ...
  {
    Pool small(16);
    CHECK(ok(ok(Summarize(readings, 0.0f, small)).Read())->value().size() == 3);
    CHECK(small.Take().capacity() > 1000);
  }
  std::puts("ok: result doesn't fit, returned in a larger block");
  // ... or asks for the size, then the generated code repeats the call
  Pool small(16);
  auto ramp_result = ok(Ramp(20000, 0.5f, small).get());
  {
    auto samples = ok(ramp_result.Read());
    CHECK(samples->size() == 20000 && (*samples)[19999] == 9999.5f);
    CHECK(ramp_result.get().Layout().size == 8 + 4 * 20000);
  }
  std::puts("ok: async function returned 20000 samples, after asking for a larger buffer");
  auto too_small = Buffer(16).Fill<flat::List<float>>(
      [](flat::Writer &w, auto &list) { return w.Copy(list, std::vector<float>(9)); });
  CHECK(!too_small.has_value() && too_small.error().kind == Kind::kTooSmall);

  tables();
  other_functions();

  waiting().get();
  nested().get();

  // methods, and passing a result on as an argument without touching it
  auto ramp = ok(ramp_result.Lease());
  {
    std::optional accumulator = start({});
    CHECK(ok(accumulator->Latest().Read())->empty());
    accumulator->Add(ramp);
    accumulator->Add(ramp);
    CHECK(ok(ok(accumulator->Samples(pool)).Read())->size() == 40000);
    std::puts("ok: result forwarded to a method");

    // the callee kept its argument and lends it: the same storage, which is still locked
    Buffer own(64);
    accumulator->Add(ok(own.Fill<flat::List<float>>([](flat::Writer &w, auto &list) {
      return w.Copy(list, std::vector<float>{1.0f, 2.0f});
    })));
    CHECK(busy(own));
    std::optional second = start({});
    {
      // has to be destroyed before the accumulator
      auto latest = accumulator->Latest();
      auto samples = ok(latest.Read());
      CHECK(samples->size() == 2 && (*samples)[0] == 1.0f && (*samples)[1] == 2.0f);
      second->Add(latest.block());
    }
    accumulator.reset();
    CHECK(busy(own));
    second.reset();
    CHECK(available(own));
  }
  std::puts("ok: argument kept and lent without a copy, free after the last lease");

  // the callee keeps the buffer of a call for the next one, and returns a different one
  {
    Accumulator accumulator = start({0.5f});
    Pool one(64);
    std::string counts;
    for (int i = 0; i < 4; ++i) {
      accumulator.Add(ramp);
      auto count = ok(accumulator.PreviousCount(one));
      counts.append(i == 0 ? "" : ", ").append(std::to_string((*ok(count.Read()))[0]));
    }
    std::printf("ok: results prepared in advance [%s]\n", counts.c_str());
  }

  // caller and callee also agree on a less aligned part of a block
  {
    MemoryBlock block(8192);
    auto part = block.CreatePartition(4, 1000);
    CHECK(part.has_value() && part->Layout().alignment == 4);
    auto samples = ok(Buffer(std::move(*part)).Fill<flat::List<float>>([](flat::Writer &w, auto &list) {
      return w.Copy(list, std::vector<float>(9, 1.0f));
    }));
    Accumulator accumulator = start({});
    accumulator.Add(samples);
    CHECK(ok(samples.Read())->size() == 9);
  }
  std::puts("ok: partition with an alignment of 4");

  // the host reuses storage after detach, so memory doesn't grow with the number of calls
  {
    Accumulator accumulator = start({});
    accumulator.Add(ramp);
    accumulator.Add(ramp);
    ok(accumulator.Samples(pool));
    const size_t pages = memory_pages(), buffers = pool.size();
    for (int i = 0; i < 1000; ++i)
      CHECK(ok(ok(accumulator.Samples(pool)).Read())->size() == 40000);
    CHECK(memory_pages() == pages && pool.size() == buffers);
  }
  std::puts("ok: 1000 calls without growing memory");

  std::puts("typed example passed");
}
