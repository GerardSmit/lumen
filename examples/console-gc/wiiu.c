/* PowerPC homebrew benchmark for Wii U. The same 750 code runs on
   Espresso. Keep the extra arena padding for the relocatable RPX. */
#include <coreinit/debug.h>
#include <coreinit/thread.h>
#include <coreinit/time.h>
#include <whb/log.h>
#include <whb/log_console.h>
#include <whb/proc.h>
#include "benchmark.h"
#include "console_gc.h"

static uint32_t ticks(void) {
    return (uint32_t)OSGetTick();
}

#ifdef LUMEN_TESTS
#define LUMEN_LINE(y, line) WHBLogPrint(line)
#define LUMEN_LOG(text) OSReport("%s", text)
#define LUMEN_TEST_HALT() while (WHBProcIsRunning()) { WHBLogConsoleDraw(); OSSleepTicks(OSMillisecondsToTicks(100)); }
#include "test_report.h"
#else
static unsigned micros(uint32_t delta) {
    return (unsigned)OSTicksToMicroseconds(delta);
}

static void benchmark(void) {
    struct lumen_measurements stats = {0};
    unsigned probe = lumen_gc_probe();
    unsigned arena = probe ? 99 : lumen_arena_example();
    int status = arena ? 99 : lumen_benchmark(&stats, ticks);
    WHBLogPrint("LUMEN GC     /     Wii U");
    WHBLogPrintf("Native LLVM scene       %s", status ? "FAILED" : "PASS");
    WHBLogPrintf("Probe %u     Reload %u     Loop %d", probe, arena, status);
    WHBLogPrintf("%u actors     %u frames", LUMEN_ACTORS, LUMEN_FRAMES);
    WHBLogPrintf("Peak live boxes       %8u", (unsigned)stats.peak_live);
    WHBLogPrintf("Collections           %8u", (unsigned)stats.collections);
    WHBLogPrint("Times in microseconds");
    WHBLogPrintf("Longest step          %8u", micros(stats.max_probe));
    WHBLogPrintf("Longest finish        %8u", micros(stats.max_finish));
    WHBLogPrintf("Longest frame         %8u", micros(stats.max_frame));
    WHBLogPrintf("Scene unload          %8u", micros(stats.unload));
}
#endif

int main(void) {
    WHBProcInit();
    WHBLogConsoleInit();
#ifdef LUMEN_TESTS
    /* Clear FPSCR[NI] only in the conformance checks, then restore it.
       Use mtfsf here because Cemu 2.6 does not implement mtfsb0. */
    union { double f; uint64_t bits; } fpscr, ieee;
    __asm__ volatile ("mffs %0" : "=f"(fpscr.f) : : "memory");
    ieee.bits = fpscr.bits & ~UINT64_C(4);
    __asm__ volatile ("mtfsf 255,%0" : : "f"(ieee.f) : "memory");
    (void)ticks;
    lumen_report();
    __asm__ volatile ("mtfsf 255,%0" : : "f"(fpscr.f) : "memory");
#else
    benchmark();
#endif
    while (WHBProcIsRunning()) {
        WHBLogConsoleDraw();
        OSSleepTicks(OSMillisecondsToTicks(100));
    }
    WHBLogConsoleFree();
    WHBProcShutdown();
    return 0;
}
