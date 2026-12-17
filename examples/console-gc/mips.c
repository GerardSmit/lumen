/* Homebrew SDK entry point. Display only after the timed loop so that text
   rendering cannot be charged to a GC poll. */
#include "benchmark.h"
#ifdef LUMEN_PSX
#include "console_gc.h"
#include <hwregs_c.h>
#include <psxetc.h>
#include <psxgpu.h>

static int stream;
#define output(...) FntPrint(stream, __VA_ARGS__)
#define MACHINE "PlayStation"
#define UNITS "scanlines"

static void init(void) {
    static DISPENV display;
    static DRAWENV draw;
    ResetGraph(0);
    SetDefDispEnv(&display, 0, 0, 320, 240);
    SetDefDrawEnv(&draw, 0, 0, 320, 240);
    setRGB0(&draw, 15, 25, 45);
    draw.isbg = 1;
    PutDispEnv(&display);
    PutDrawEnv(&draw);
    FntLoad(960, 256);
    /* Leave room for four optional measurement lines below the grid. */
    stream = FntOpen(16, 20, 288, 200, 0, 512);
    TIMER_CTRL(1) = 0x0100; /* Counter 1 counts horizontal blanks. */
}

/* Extend the 16-bit scanline clock. Consecutive samples of any single
   measured interval must be less than 65,536 scanlines apart. */
static uint32_t ticks(void) {
    static uint32_t total;
    uint16_t now = TIMER_VALUE(1);
    total += (uint16_t)(now - total);
    return total;
}

static void show(void) {
    FntFlush(stream);
    DrawSync(0);
    VSync(0);
    SetDispMask(1);
}
#else
#include <libdragon.h>
#include <stdio.h>
#define output printf
#define MACHINE "Nintendo 64"
#define UNITS "microseconds"

/* Only these integer-only entry points are callable from libdragon. */
extern uint32_t n64_gc_probe(void);
extern uint32_t n64_arena_example(void);
extern int n64_benchmark(struct lumen_measurements *, uint32_t (*)(void));
#define lumen_gc_probe n64_gc_probe
#define lumen_arena_example n64_arena_example
#define lumen_benchmark n64_benchmark

static void init(void) {
    console_init();
    console_set_render_mode(RENDER_MANUAL);
}

/* Zero-argument leaf, no access to the caller's argument area. */
static uint32_t ticks(void) { return TICKS_READ(); }
static void show(void) { console_render(); }
#endif

#ifdef LUMEN_TESTS
#define LUMEN_LINE(y, line) output("%s\n", line)
#ifdef LUMEN_PSX
#include <stdio.h>
#define LUMEN_LOG(text) printf("%s", text)
#else
#define LUMEN_N64
#endif
#define LUMEN_TEST_HALT() show()
#define LUMEN_TEST_STACK (48 * 1024)
#include "test_report.h"
#endif

static unsigned duration(uint32_t delta) {
#ifdef LUMEN_PSX
    return (unsigned)delta;
#else
    return (unsigned)TICKS_TO_US((uint64_t)delta);
#endif
}

int main(void) {
    init();
#ifdef LUMEN_TESTS
    (void)ticks;
    (void)duration;
    lumen_report();
#else
    struct lumen_measurements stats = {0};
    unsigned probe = lumen_gc_probe();
    unsigned arena = probe ? 99 : lumen_arena_example();
    int result = arena ? 99 : lumen_benchmark(&stats, ticks);
    output("LUMEN GC   /   " MACHINE "\n\n");
    output("Native scene                %s\n\n", result ? "FAIL" : "PASS");
    output("Probe %u   Reload %u   Loop %d\n\n", probe, arena, result);
    output("96 actors   /   180 updates\n");
    output("Peak live boxes       %8u\n", (unsigned)stats.peak_live);
    output("Collections           %8u\n\n", (unsigned)stats.collections);
    output("Times in " UNITS "\n");
    output("Longest probe         %8u\n", duration(stats.max_probe));
    output("Longest finish        %8u\n", duration(stats.max_finish));
    output("Longest update        %8u\n", duration(stats.max_frame));
    output("Scene unload          %8u\n", duration(stats.unload));
#endif
    show();
    for (;;) {
#ifdef LUMEN_PSX
        VSync(0);
#else
        wait_ms(100);
#endif
    }
}
