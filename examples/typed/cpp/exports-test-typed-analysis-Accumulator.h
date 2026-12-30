// The generator only creates this file if it doesn't exist, so the members are added here
#pragma once
#include "wit.h"
#include "wit_shm.h"
#include <optional>
#include <vector>

namespace exports {
namespace test {
namespace typed {
namespace analysis {
class Accumulator : public wit::ResourceExportBase<Accumulator> {
  using Samples_ = wit::flat::List<float>;
  std::vector<float> all_;
  std::optional<::test::shm::exchange::Block<Samples_>> latest_;

public:
  static void Dtor(Accumulator *self);
  Accumulator() = default;
  static Owned New() { return Owned(new Accumulator()); }
  void Add(::test::shm::exchange::Input<Samples_> samples);
  std::expected<::test::shm::exchange::Reply<Samples_>, wit::shm::CallError>
  Samples(::test::shm::exchange::Output<Samples_> result);
  std::expected<::test::shm::exchange::Reply<Samples_>, wit::shm::CallError>
  Latest(::test::shm::exchange::Output<Samples_> result);
  static int32_t ResourceNew(Accumulator *self);
  static Accumulator *ResourceRep(int32_t id);
  static void ResourceDrop(int32_t id);
};
} // namespace analysis
} // namespace typed
} // namespace test
} // namespace exports
