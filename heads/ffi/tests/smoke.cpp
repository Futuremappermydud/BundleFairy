// Built and run by `cargo xtask ffi`. Checks the header against the library.
#include <cstdio>

#include "bundle_fairy.hpp"

#define CHECK(condition)                                 \
  if (!(condition)) {                                    \
    std::fprintf(stderr, "failed: %s\n", #condition);    \
    return 1;                                            \
  }

int main() {
  CHECK(bundle_fairy::compatible());
  auto junk = bundle_fairy::inspect("junk");
  CHECK(junk.status() == BF_UNSUPPORTED);
  CHECK(!junk.text().empty() && junk.data().empty());
  CHECK(bundle_fairy::convert("junk", "nope").status() == BF_INVALID_ARGUMENT);
  CHECK(bundle_fairy::inspect("PK\x03\x04junk").status() == BF_MALFORMED);
  auto avatar = bundle_fairy::describe_avatar("junk");
  CHECK(avatar.status() == BF_UNSUPPORTED || avatar.status() == BF_MALFORMED);
  CHECK(!avatar.text().empty() && avatar.data().empty());
  auto key = bundle_fairy::cache_key("junk", "quest-birp-multiview");
  CHECK(key.ok() && key.text().size() == 64);
  CHECK(key.text() != bundle_fairy::cache_key("junk2", "quest-birp-multiview").text());
  CHECK(bundle_fairy::cache_key("junk", "nope").status() == BF_INVALID_ARGUMENT);
  CHECK(bf_cache_key(nullptr, 0, nullptr) != nullptr);
  CHECK(bf_result_status(nullptr) == BF_INVALID_ARGUMENT);
  bf_result_free(nullptr);
  std::puts("ffi ok");
}
