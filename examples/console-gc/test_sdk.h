/* Test-only borrowed range. The script calls a typed C import which
   gives the SDK a pointer and a byte count. The SDK may not retain it
   or poll the heap. This function runs on the test owner thread. */
#ifndef LUMEN_TEST_SDK_H
#define LUMEN_TEST_SDK_H
#ifndef SGDK_GCC
#include <string.h>
#endif

typedef uint32_t (*lumen_sdk_query)(const char *, uint32_t);

#ifdef LUMEN_N64
/* The assembly entry reserves the O64 outgoing argument area. */
extern uint32_t n64_sdk_query(const char *, uint32_t);
#define LUMEN_SDK_QUERY n64_sdk_query
#else
#define LUMEN_SDK_QUERY lumen_test_measure
static
#endif
uint32_t lumen_test_measure(const char *p, uint32_t size) {
    if (!p || (size != 2 && size != 3) || p[0] != 'L' || p[size-1] != 'M')
        return 0;
    /* The borrowed range does not include a C terminator. */
    char copy[4];
    for (uint32_t i = 0; i < size; ++i) copy[i] = p[i];
    copy[size] = 0;
    /* Use the SDK declaration, including SGDK's narrower result type.
       Volatile dispatch prevents constant folding or builtin substitution. */
    __typeof__(&strlen) volatile sdk_length = &strlen;
    uint32_t measured = (uint32_t)sdk_length(copy);
    if (LUMEN_TEST_BAD_SDK && size == 3)
        ++measured;
    return measured;
}

#if LUMEN_TEST_DEVICE
extern unsigned lumen_test_cases(unsigned char *codes, lumen_sdk_query query, uint32_t *peak);
#else
extern unsigned lumen_test_cases(unsigned char *codes, lumen_sdk_query query);
#endif
#endif
