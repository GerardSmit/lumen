/* Run the native scene on a platform and measure with its own clock.
   The callback must return a wrapping 32-bit tick count, with at most
   one wrap per sample. All maxima are in ticks. */
#ifndef LUMEN_CONSOLE_BENCH_H
#define LUMEN_CONSOLE_BENCH_H

#ifdef SGDK_GCC
/* The bundled m68k-elf toolchain omits the standard C headers. */
#ifndef uint32_t
typedef __UINT32_TYPE__ uint32_t;
#endif
#else
#include <stdint.h>
#endif

enum { LUMEN_ACTORS = 96, LUMEN_TEMPORARIES = 8, LUMEN_FRAMES = 180 };
struct lumen_measurements {
    uint32_t peak_live, collections;
    uint32_t max_probe, max_finish, max_frame, unload;
#ifdef __NDS__
    uint16_t live_before_poll[LUMEN_FRAMES];
#endif
};

int lumen_benchmark(struct lumen_measurements *out, uint32_t (*ticks)(void));
#if defined(LUMEN_GBA) || defined(LUMEN_MD)
#ifdef LUMEN_GBA
enum { LUMEN_SMALL_ACTORS = 32, LUMEN_SMALL_TEMPORARIES = 4, LUMEN_SMALL_WORK = 64 };
#else
enum { LUMEN_SMALL_ACTORS = 4, LUMEN_SMALL_TEMPORARIES = 1, LUMEN_SMALL_WORK = 16 };
#endif
int lumen_benchmark_small(struct lumen_measurements *out, uint32_t (*ticks)(void));
#endif

#endif
