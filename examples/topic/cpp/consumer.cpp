// Two subscribers reading the same memory. This prints the same lines as ../main in Rust, which
// also shows how to publish.
#include "consumer_cpp.h"
#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

using namespace test::shm::exchange;
using namespace test::topic::sensor;
namespace flat = wit::flat;
using FlatSample = flat_types::test_topic_sensor::Sample;
using Message = flat::List<FlatSample>;

static std::string describe(const Block<Message> &block) {
  auto samples = block.Read();
  if (!samples.has_value()) {
    std::fprintf(stderr, "invalid message\n");
    std::exit(1);
  }
  std::string result;
  for (const FlatSample &sample : **samples) {
    if (!result.empty())
      result += ", ";
    result += std::string(sample.channel.view()) + " [";
    const char *separator = "";
    for (float value : sample.values) {
      char text[32];
      std::snprintf(text, sizeof(text), "%s%.1f", separator, static_cast<double>(value));
      result += text;
      separator = ", ";
    }
    result += "] ";
    if (sample.note.has_value())
      result += sample.note->view();
  }
  return result;
}

static wit::Task<std::vector<std::string>> collect(Stream<Message> stream) {
  std::vector<std::string> received;
  // the publisher gets its memory back at the end of the loop
  while (auto block = co_await stream.Next())
    received.push_back(describe(*block));
  co_return received;
}

static wit::Task<void> example() {
  // each call subscribes
  auto first = collect(Samples(1));
  auto second = collect(Samples(1));
  co_await Run(3);
  auto a = co_await first;
  auto b = co_await second;
  for (const auto &line : a)
    std::puts(line.c_str());
  if (a.size() != 3 || a != b) {
    std::fprintf(stderr, "received %zu and %zu messages\n", a.size(), b.size());
    std::exit(1);
  }
  std::puts("ok: both subscribers got the same data");
}

int main() { example().get(); }
