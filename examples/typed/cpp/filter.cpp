// Reads its arguments and creates its results in shared memory, the same as ../filter in Rust
#include "filter_cpp.h"
#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <numeric>
#include <string>

namespace flat = wit::flat;
// not the struct for copying, which has the same name
using FlatReading = flat_types::test_typed_analysis::Reading;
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
  // the size is known: this function insists on the buffer of the caller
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

std::expected<Reply<flat::List<float>>, CallError>
Accumulator::Latest(Output<flat::List<float>> result) {
  // ignores the buffer of the caller
  if (latest_.has_value())
    return latest_->Clone();
  return result.Fill([](flat::Writer &, flat::List<float> &) { return true; }); // empty
}

} // namespace exports::test::typed::analysis
