/* BundleFairy C ABI. Thread-safe; results may be used from any thread. */
#ifndef BUNDLE_FAIRY_H
#define BUNDLE_FAIRY_H

#include <stddef.h>
#include <stdint.h>

#define BF_ABI_VERSION 1u

#ifdef __cplusplus
extern "C" {
#endif

enum {
  BF_OK = 0,
  BF_INVALID_ARGUMENT = 1,
  BF_MALFORMED = 2,
  BF_UNSUPPORTED = 3,
  BF_LIMIT_EXCEEDED = 4,
  BF_INTERNAL = 5
};

typedef struct BfResult BfResult;

/* Compare with BF_ABI_VERSION before calling anything else. */
uint32_t bf_abi_version(void);
/* Changes when conversion output may change. Include it in cache keys. */
uint32_t bf_translator_revision(void);

/* Both always return a result, which the caller frees. They block, so call
 * them off the main thread. `target` is a profile id such as "pc-birp-spi". */
BfResult *bf_inspect(const uint8_t *input, size_t input_len);
BfResult *bf_convert(const uint8_t *input, size_t input_len, const char *target);

/* Like bf_convert, plus UTF-8 global device-depth samplers, one per line.
 * depth may be NULL when depth_len is zero. */
BfResult *bf_convert_with_depth(const uint8_t *input, size_t input_len, const char *target,
                                const uint8_t *depth, size_t depth_len);

int32_t bf_result_status(const BfResult *result);
/* Converted bytes. Valid until the result is freed. */
const uint8_t *bf_result_data(const BfResult *result, size_t *len);
/* UTF-8, NOT NUL-terminated: JSON when status is BF_OK, else a message. */
const uint8_t *bf_result_text(const BfResult *result, size_t *len);
void bf_result_free(BfResult *result);

#ifdef __cplusplus
}
#endif
#endif
