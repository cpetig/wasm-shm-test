// Reads its arguments and creates its results in shared memory, the same as ../filter in Rust
#include "filter_cpp.h"
#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <numeric>
#include <string>
#include <utility>

namespace flat = wit::flat;
// not the struct for copying, which has the same name
using FlatReading = flat_types::test_typed_analysis::Reading;
using FlatEvent = flat_types::test_typed_analysis::Event;
using FlatChecks = flat_types::test_typed_analysis::Checks;
using FlatLevel = flat_types::test_typed_analysis::Level;
using namespace ::test::shm::exchange;

/// The argument is accessible until the result of this function gets destroyed
template <class T> static Access<T> view(const Input<T> &input) {
  auto access = input.Read();
  if (!access.has_value())
    std::abort(); // not accessible, or the caller sent invalid data
  return std::move(*access);
}

static float average(const flat::List<float> &samples) {
  return std::accumulate(samples.begin(), samples.end(), 0.0f) / static_cast<float>(samples.size());
}

namespace exports::test::typed::analysis {

using Summary = flat::Result<flat::List<flat::String>, flat::String>;

std::expected<Reply<Summary>, CallError> Summarize(Input<flat::List<FlatReading>> argument,
                                                   float threshold, Output<Summary> result) {
  auto access = view(argument);
  const flat::List<FlatReading> &readings = *access;
  auto empty = std::find_if(readings.begin(), readings.end(),
                            [](const FlatReading &r) { return r.samples.empty(); });
  if (empty != readings.end()) {
    return result.Fill([&](flat::Writer &w, Summary &summary) {
      return w.Set(summary.emplace_error(), empty->name);
    });
  }
  auto selected = [&](const FlatReading &r) { return average(r.samples) >= threshold; };
  // called again with a larger buffer if the one of the caller is too small
  return result.Fill([&](flat::Writer &w, Summary &summary) {
    auto count = std::count_if(readings.begin(), readings.end(), selected);
    flat::String *line = w.Allocate(summary.emplace(), static_cast<size_t>(count));
    if (line == nullptr)
      return false;
    for (const FlatReading &r : readings) {
      if (!selected(r))
        continue;
      char number[32];
      std::snprintf(number, sizeof(number), "%g", static_cast<double>(average(r.samples)));
      // the only heap allocation, just because formatting is easier this way
      std::string text = std::to_string(r.id) + ": ";
      text.append(r.name.view()).append(" = ").append(number).append(" (");
      text.append(r.comment ? r.comment->view() : "-").append(")");
      w.Set(*line++, text);
    }
    return true;
  });
}

uint32_t Count(Input<flat::List<FlatReading>> readings) {
  return static_cast<uint32_t>(view(readings)->size());
}

uint32_t Version() { return 1; }

wit::Task<std::expected<Reply<flat::List<float>>, CallError>>
Ramp(uint32_t count, float step, Output<flat::List<float>> result) {
  // the size is known, so ask the caller for a larger buffer instead of creating one
  const uint32_t required = 8 + 4 * count;
  if (result.capacity() < required)
    co_return result.Overflow(required);
  co_return result.Fill([&](flat::Writer &w, flat::List<float> &list) {
    float *samples = w.Allocate(list, count);
    if (samples == nullptr)
      return false;
    for (uint32_t i = 0; i < count; ++i)
      samples[i] = static_cast<float>(i) * step;
    return true;
  });
}

// a `map` has the same layout as a list of tuples
using FlatTables = flat::List<flat::Tuple<flat::String, flat_types::test_typed_analysis::Table>>;
using FlatSums = flat::List<flat::Tuple<flat::String, flat::Tuple<flat::Array<float, 2>, flat::String>>>;

std::expected<Reply<FlatSums>, CallError> Sums(Input<FlatTables> argument, Output<FlatSums> result) {
  auto access = view(argument);
  const FlatTables &tables = *access;
  return result.Fill([&](flat::Writer &w, FlatSums &list) {
    auto *entry = w.Allocate(list, tables.size());
    if (entry == nullptr)
      return false;
    for (const auto &[name, table] : tables) {
      w.Set(entry->Get<0>(), name);
      auto &[sums, labels] = entry->Get<1>();
      for (size_t i = 0; i < sums.size(); ++i)
        sums[i] = std::accumulate(table.rows[i].begin(), table.rows[i].end(), 0.0f);
      std::string text(table.labels[0].view());
      w.Set(labels, text.append("+").append(table.labels[1].view()));
      ++entry;
    }
    return true;
  });
}

wit::Task<std::expected<Owned<flat::String>, CallError>>
Gather(std::tuple<Stream<flat::String>, std::optional<Future<flat::String>>> parts,
       Output<flat::String> result) {
  auto &[words, last] = parts;
  std::string all;
  auto append = [&](const Block<flat::String> &block) {
    auto word = block.Read();
    if (!word.has_value())
      std::abort(); // the caller sent invalid data
    all.append(all.empty() ? "" : " ").append((*word)->view());
  };
  while (auto word = co_await words.Next())
    append(*word);
  if (last.has_value())
    append(co_await last->Get());
  co_return result.Fill([&](flat::Writer &w, flat::String &text) { return w.Set(text, all); });
}

static wit::Task<void> send(wit::FutureWriter<Lease> writer, Lease block) {
  // false if the caller isn't interested
  co_await writer.write(std::move(block));
}

wit::Task<std::tuple<uint32_t, Future<flat::String>>> Delayed(Input<flat::String> text) {
  const auto count = static_cast<uint32_t>(view(text)->view().size());
  auto [writer, reader] = wit::future_new<Lease>();
  // stays leased after the end of this call
  wit::spawn(send(std::move(writer), text.ToBlock().into_lease()));
  co_return std::tuple<uint32_t, Future<flat::String>>(count, std::move(reader));
}

void Pause(bool active) {
  if (active)
    wit::backpressure_inc();
  else
    wit::backpressure_dec();
}

wit::Task<std::expected<Owned<flat::List<FlatEvent>>, CallError>>
Watch(Input<flat::List<float>> samples, wit::FutureReader<float> limit_reader, Checks checks,
      Output<flat::List<FlatEvent>> result) {
  // already accessible while this waits
  auto access = view(samples);
  const flat::List<float> &values = *access;
  const float limit = co_await limit_reader.read();
  auto enabled = [&](Checks check) { return (checks & check) == check; };
  // calls `f` with the position, the new value and the level
  auto crossings = [&](auto f) {
    uint32_t count = 0;
    for (uint32_t i = 1; i < values.size(); ++i) {
      const bool before = values[i - 1] >= limit, now = values[i] >= limit;
      if (!before && now && enabled(Checks::kRising))
        f(count++, i, values[i], values[i] >= 2 * limit ? FlatLevel::kAlarm : FlatLevel::kWarning);
      else if (before && !now && enabled(Checks::kFalling))
        f(count++, i, values[i], FlatLevel::kInfo);
    }
    return count;
  };
  co_return result.Fill([&](flat::Writer &w, flat::List<FlatEvent> &list) {
    const uint32_t count = crossings([](uint32_t, uint32_t, float, FlatLevel) {});
    FlatEvent *events = w.Allocate(list, std::max(count, 1u) + 2);
    if (events == nullptr)
      return false;
    crossings([&](uint32_t index, uint32_t position, float value, FlatLevel level) {
      auto &crossing = events[index].emplace_crossing();
      crossing.Get<0>() = position;
      crossing.Get<1>() = value;
      crossing.Get<2>() = level;
    });
    if (count == 0) {
      // the type inside of shared memory differs from the one of the parameter
      events[0].emplace_quiet() =
          (enabled(Checks::kRising) ? FlatChecks::kRising : FlatChecks::k_None) |
          (enabled(Checks::kFalling) ? FlatChecks::kFalling : FlatChecks::k_None);
    }
    FlatEvent *last = events + std::max(count, 1u);
    w.Set(last[0].emplace_message(), std::to_string(values.size()) + " samples");
    last[1].emplace_end();
    return true;
  });
}

// both are large enough, otherwise this aborts
static Block<flat::List<float>> no_samples() {
  return std::move(Buffer(16).Fill<flat::List<float>>([](flat::Writer &, auto &) { return true; }).value());
}

static Owned<flat::List<uint32_t>> prepare(Buffer buffer, size_t count) {
  auto value = std::move(buffer).Write<flat::List<uint32_t>>([&](flat::Writer &w, auto &list) {
    return w.Copy(list, std::vector{static_cast<uint32_t>(count)});
  });
  return std::move(value.value());
}

Accumulator::Accumulator(Input<flat::List<float>> start)
    : latest_(no_samples()), prepared_(prepare(Buffer(16), view(start)->size())) {
  auto access = view(start);
  all_.assign(access->begin(), access->end());
}

void Accumulator::Dtor(Accumulator *self) { delete self; }

void Accumulator::Add(Input<flat::List<float>> samples) {
  // keeps the storage of the caller leased, there is no copy of the contents
  latest_ = samples.ToBlock();
  auto access = view(samples);
  all_.insert(all_.end(), access->begin(), access->end());
}

std::expected<Reply<flat::List<float>>, CallError>
Accumulator::Samples(Output<flat::List<float>> result) {
  return result.Fill([&](flat::Writer &w, flat::List<float> &list) { return w.Copy(list, all_); });
}

Block<flat::List<float>> Accumulator::Latest() { return latest_.Clone(); }

std::expected<Reply<flat::List<uint32_t>>, CallError>
Accumulator::PreviousCount(Output<flat::List<uint32_t>> result) {
  // keeps the buffer of this call for the next one
  return std::exchange(prepared_, prepare(std::move(result).into_buffer(), all_.size()));
}

} // namespace exports::test::typed::analysis

// the function which doesn't belong to an interface
std::expected<Reply<flat::String>, CallError>
exports::filter::Join(Input<flat::List<flat::String>> argument, Output<flat::String> result) {
  auto words = view(argument);
  return result.Fill([&](flat::Writer &w, flat::String &text) {
    std::string joined;
    for (const flat::String &word : *words)
      joined.append(joined.empty() ? "" : " ").append(word.view());
    return w.Set(text, joined);
  });
}
