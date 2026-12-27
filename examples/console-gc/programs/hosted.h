/* The services a program needs from the desktop system: memory, clocks and panics. */
#ifndef LUMEN_HOSTED_H
#define LUMEN_HOSTED_H
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <malloc.h>
#endif

#ifndef _WIN32
/* The prebuilt core library's unwind tables name it. The runtime aborts and never unwinds. */
void rust_eh_personality(void) {}
#endif
static double host_clock(uint32_t source) {
    struct timespec now;
#ifdef _WIN32
    if (!source) return (double)clock() / CLOCKS_PER_SEC;
    if (!timespec_get(&now, TIME_UTC)) return 0.0;
#else
    if (clock_gettime(source ? CLOCK_REALTIME : CLOCK_MONOTONIC, &now) != 0) return 0.0;
#endif
    return (double)now.tv_sec + (double)now.tv_nsec * 1e-9;
}

/* malloc already aligns to two pointers; only larger alignments pay for _aligned_malloc's header. */
#define LUMEN_MALLOC_ALIGN (2 * sizeof(void *))

void *console_alloc(size_t size, size_t alignment) {
#ifdef _WIN32
    if (alignment <= LUMEN_MALLOC_ALIGN) return malloc(size ? size : 1);
    return _aligned_malloc(size, alignment);
#else
    /* The optional resize hook receives only these malloc blocks. */
    if (alignment <= sizeof(void *)) return malloc(size ? size : 1);
    return aligned_alloc(alignment, (size + alignment - 1) / alignment * alignment);
#endif
}

void console_free(void *ptr, size_t size, size_t alignment) {
    (void)size;
#ifdef _WIN32
    if (alignment <= LUMEN_MALLOC_ALIGN) free(ptr);
    else _aligned_free(ptr);
#else
    (void)alignment;
    free(ptr);
#endif
}

void console_trace(const char *file, uint32_t length, uint32_t line) {
    fprintf(stderr, "panic at %.*s:%u\n", (int)length, file, (unsigned)line);
}

void console_panic(void) {
    fputs("lumen: runtime panic\n", stderr);
    fflush(stderr);
    _Exit(134);
}
#endif
