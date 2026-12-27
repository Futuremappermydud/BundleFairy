// C++17 wrapper over the C ABI, for Quest mods.
#pragma once

#include <memory>
#include <string>
#include <string_view>

#include "bundle_fairy.h"

namespace bundle_fairy {

class Result {
 public:
  explicit Result(BfResult *raw) : raw_(raw) {}

  bool ok() const { return status() == BF_OK; }
  int32_t status() const { return bf_result_status(raw_.get()); }
  // Both views live as long as this Result.
  std::string_view data() const { return view(bf_result_data); }
  std::string_view text() const { return view(bf_result_text); }

 private:
  struct Free {
    void operator()(BfResult *raw) const { bf_result_free(raw); }
  };

  std::string_view view(const uint8_t *(*get)(const BfResult *, size_t *)) const {
    size_t len = 0;
    auto *bytes = get(raw_.get(), &len);
    return {reinterpret_cast<const char *>(bytes), len};
  }

  std::unique_ptr<BfResult, Free> raw_;
};

inline bool compatible() { return bf_abi_version() == BF_ABI_VERSION; }

inline Result inspect(std::string_view input) {
  return Result(bf_inspect(reinterpret_cast<const uint8_t *>(input.data()), input.size()));
}

inline Result convert(std::string_view input, const std::string &target) {
  return Result(bf_convert(reinterpret_cast<const uint8_t *>(input.data()), input.size(),
                           target.c_str()));
}

inline Result describe_avatar(std::string_view input) {
  return Result(
      bf_describe_avatar(reinterpret_cast<const uint8_t *>(input.data()), input.size()));
}

inline Result cache_key(std::string_view input, const std::string &target) {
  return Result(bf_cache_key(reinterpret_cast<const uint8_t *>(input.data()), input.size(),
                             target.c_str()));
}

}  // namespace bundle_fairy
