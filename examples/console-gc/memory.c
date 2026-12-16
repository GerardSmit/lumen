/* M68000 only. The compiler-builtins word copy can lose the first bytes
   of a pointer when the source and destination differ in alignment. The
   68000 ABI only requires two-byte alignment for a four-byte pointer. */
#include "console_gc.h"

void *memcpy(void *restrict dst, const void *restrict src, size_t count) {
    unsigned char *d = dst;
    const unsigned char *s = src;
    while (count--)
        *d++ = *s++;
    return dst;
}

__attribute__((weak, noreturn)) void abort(void) {
    console_panic();
    __builtin_unreachable();
}
