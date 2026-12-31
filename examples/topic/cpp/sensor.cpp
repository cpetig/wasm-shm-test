// Offers a topic to other components, the same as ../sensor in Rust
#include "producer_c_cpp.h"
#include <cstdio>
#include <cstdlib>
#include <memory>

using namespace ::test::shm::exchange;
using ::test::shm::pub_sub::Topic;
namespace flat = wit::flat;
// not the struct for copying, which has the same name
using FlatSample = flat_types::test_topic_sensor::Sample;
using Message = flat::List<FlatSample>;

static std::shared_ptr<Topic<Message>> current;

// the tasks share the ownership, as they use it while they wait
static std::shared_ptr<Topic<Message>> topic() {
  // four buffers: this waits if the subscribers keep more than three messages
  if (!current)
    current = std::make_shared<Topic<Message>>(4, 1024);
  return current;
}

static void check(const Expected<void> &result) {
  if (!result.has_value()) {
    std::fprintf(stderr, "sensor.cpp: publish failed: %d %u\n", static_cast<int>(result.error().kind),
                 static_cast<unsigned>(result.error().value));
    std::abort();
  }
}

namespace exports::test::topic::sensor {

Stream<Message> Samples(uint32_t queue) { return ::topic()->Subscribe(queue); }

wit::Task<uint32_t> Merge(Stream<Message> more) {
  auto topic = ::topic();
  uint32_t count = 0;
  while (auto block = co_await more.Next()) {
    // the subscribers would refuse invalid data, but there is no need to bother them
    if (!block->Read().has_value())
      continue;
    check(co_await topic->Forward(std::move(*block)));
    ++count;
  }
  co_return count;
}

wit::Task<void> Run(uint32_t count) {
  auto topic = ::topic();
  // more than a buffer: the subscribers don't notice, and the buffer is free again
  auto too_large = co_await topic->Publish(
      [](flat::Writer &w, Message &samples) { return w.Allocate(samples, 100) != nullptr; });
  if (too_large.has_value() || too_large.error().kind != CallError::Kind::kTooSmall)
    std::abort();
  for (uint32_t i = 0; i < count; ++i) {
    co_await wasi::clocks::monotonic_clock::WaitFor(20'000'000);
    check(co_await topic->Publish([i](flat::Writer &w, Message &samples) {
      FlatSample *sample = w.Allocate(samples, 2);
      if (sample == nullptr)
        return false;
      for (auto [channel, factor] : {std::pair{"left", 1.0f}, std::pair{"right", -0.5f}}) {
        w.Set(sample->channel, channel);
        float *values = w.Allocate(sample->values, 3);
        if (values == nullptr)
          return false;
        for (uint32_t j = 0; j < 3; ++j)
          values[j] = static_cast<float>(i * 3 + j) * factor;
        if (i == 0)
          w.Set(sample->note.emplace(), "first");
        ++sample;
      }
      return true;
    }));
  }
  // ends all streams
  current.reset();
}

} // namespace exports::test::topic::sensor
