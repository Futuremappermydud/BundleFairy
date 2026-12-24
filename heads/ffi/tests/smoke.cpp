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
  CHECK(bf_result_status(nullptr) == BF_INVALID_ARGUMENT);
  bf_result_free(nullptr);
  std::puts("ffi ok");
}
