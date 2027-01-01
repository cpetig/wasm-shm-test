// The generator only creates this file if it doesn't exist, so the members are added here
#pragma once
#include "wit.h"
#include "wit_shm.h"
#include <vector>

namespace exports {
namespace test {
namespace typed {
namespace analysis {
class Accumulator : public wit::ResourceExportBase<Accumulator> {
  using Samples_ = wit::flat::List<float>;
  using Count_ = wit::flat::List<uint32_t>;
  // an address with the symmetric ABI, otherwise an index
  using handle_t = wit::ResourceExportBase<Accumulator>::handle_t;
  std::vector<float> all_;
  ::test::shm::exchange::Block<Samples_> latest_;
  // the result of the next call of `PreviousCount`
  ::test::shm::exchange::Owned<Count_> prepared_;

public:
  static void Dtor(Accumulator *self);
  explicit Accumulator(::test::shm::exchange::Input<Samples_> start);
  static Owned New(::test::shm::exchange::Input<Samples_> start) {
    return Owned(new Accumulator(std::move(start)));
  }
  void Add(::test::shm::exchange::Input<Samples_> samples);
  std::expected<::test::shm::exchange::Reply<Samples_>, wit::shm::CallError>
  Samples(::test::shm::exchange::Output<Samples_> result);
  ::test::shm::exchange::Block<Samples_> Latest();
  std::expected<::test::shm::exchange::Reply<Count_>, wit::shm::CallError>
  PreviousCount(::test::shm::exchange::Output<Count_> result);
  static handle_t ResourceNew(Accumulator *self);
  static Accumulator *ResourceRep(handle_t id);
  static void ResourceDrop(handle_t id);
};
} // namespace analysis
} // namespace typed
} // namespace test
} // namespace exports
