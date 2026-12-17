/* Run on an original DS or DS Lite with BlocksDS. */
#include <nds.h>
#include <stdio.h>
#include "benchmark.h"
#include "console_gc.h"

/* Plot actual pre-poll counts on the main display. The screen and sample
   history live outside the fixed GC arena. */
static PrintConsole top;
static PrintConsole *bottom;
static u16 *pixels;

static void rectangle(int x, int y, int width, int height, u16 color) {
    for (int j = 0; j < height; ++j)
        for (int i = 0; i < width; ++i)
            pixels[(y + j) * 256 + x + i] = color;
}

static void chart(const struct lumen_measurements *stats) {
    const u16 base = ARGB16(1, 2, 4, 7);
    const u16 actors = ARGB16(1, 3, 16, 20);
    const u16 cycles = ARGB16(1, 27, 24, 9);
    const u16 grid = ARGB16(1, 6, 9, 13);
    const int left = 48, floor = 144, height = 88;
    _Static_assert(LUMEN_FRAMES <= 200, "chart width");
    consoleSelect(&top);
    consoleClear();
    rectangle(0, 0, 256, 192, base);
    rectangle(16, 30, 224, 1, grid);
    consoleSetCursor(&top, 2, 2);
    printf("\x1b[96mLUMEN\x1b[0m   /   LIVE OBJECTS\n");
    if (stats) {
        for (int i = 0; i <= 2; ++i) {
            int y = floor - i * height / 2;
            rectangle(left - 4, y, LUMEN_FRAMES + 8, 1, grid);
            consoleSetCursor(&top, 1, y / 8);
            printf("%4u\n", (unsigned)(i * stats->peak_live / 2));
        }
        int steady = LUMEN_ACTORS * height / stats->peak_live;
        for (int frame = 0; frame < LUMEN_FRAMES; ++frame) {
            int h = stats->live_before_poll[frame] * height / stats->peak_live;
            rectangle(left + frame, floor - steady, 1, steady, actors);
            rectangle(left + frame, floor - h, 1, h - steady, cycles);
        }
        consoleSetCursor(&top, 6, 5);
        printf("Before each GC step\n");
        consoleSetCursor(&top, 6, 19);
        printf("1       frame       %u\n", LUMEN_FRAMES);
        rectangle(32, 176, 8, 8, actors);
        rectangle(136, 176, 8, 8, cycles);
        consoleSetCursor(&top, 6, 22);
        printf("Actors       Cycles\n");
    } else {
        consoleSetCursor(&top, 4, 11);
        printf("Measuring %u frames...\n", LUMEN_FRAMES);
    }
    consoleSelect(bottom);
}

#ifdef LUMEN_TESTS
#define LUMEN_LINE(y, line) printf("%s\n", line)
#define LUMEN_LOG(text) nocashMessage(text)
#define LUMEN_TEST_HALT() for (;;) swiWaitForVBlank()
#define LUMEN_TEST_CLOCK cpuGetTiming
#define LUMEN_THREAD_STACK (128 * 1024)
#define LUMEN_TEST_STACK (LUMEN_THREAD_STACK - 8 * 1024)
#include "test_report.h"

/* The main stack is the 16 KiB DTCM. Ordinary programs recurse deeper. */
static int report(void *arg) {
    (void)arg;
    lumen_report();
    return 0;
}
#endif

static void run(void) {
    chart(NULL);
    consoleClear();
    printf("\n \x1b[96mLumen GC  /  Nintendo DS\x1b[0m\n");
    printf(" ARM9 native  +  LLVM\n\n");
    unsigned probe = lumen_gc_probe();
    unsigned arena = probe ? 0 : lumen_arena_example();
    if (probe || arena) {
        printf(" FAILED   %s code %u\n", probe ? "probe" : "arena", probe ? probe : arena);
        return;
    }
    printf(" 256 objects and reloads OK\n\n");
    static struct lumen_measurements stats;
    cpuStartTiming(0);
    int status = lumen_benchmark(&stats, cpuGetTiming);
    cpuEndTiming();
    if (status) {
        printf(" FAILED   benchmark code %d\n", status);
        return;
    }
    chart(&stats);
    printf(" \x1b[92mPASS\x1b[0m     %u frames\n", (unsigned)LUMEN_FRAMES);
    printf(" %u actors   +   %u cycles/frame\n", LUMEN_ACTORS, LUMEN_TEMPORARIES);
    printf(" 12 KiB arena   /   8 KiB slab\n\n");
    printf(" Peak live boxes   %7u\n", (unsigned)stats.peak_live);
    printf(" Completed passes  %7u\n\n", (unsigned)stats.collections);
    printf(" Longest step      %7u us\n", (unsigned)timerTicks2usec(stats.max_probe));
    printf(" Longest finish    %7u us\n", (unsigned)timerTicks2usec(stats.max_finish));
    printf(" Longest frame     %7u us\n", (unsigned)timerTicks2usec(stats.max_frame));
    printf(" Scene unload      %7u us\n", (unsigned)timerTicks2usec(stats.unload));
    printf("\n A  Run again     START  Exit\n");
}

int main(void) {
    bottom = consoleDemoInit();
#ifdef LUMEN_TESTS
    cothread_t thread = cothread_create(report, NULL, LUMEN_THREAD_STACK, 0);
    while (thread && !cothread_has_joined(thread))
        cothread_yield();
    for (;;)
        swiWaitForVBlank();
#endif
    videoSetMode(MODE_5_2D);
    vramSetBankA(VRAM_A_MAIN_BG);
    vramSetBankB(VRAM_B_MAIN_BG);
    int bitmap = bgInit(3, BgType_Bmp16, BgSize_B16_256x256, 8, 0);
    bgSetPriority(bitmap, 3);
    pixels = bgGetGfxPtr(bitmap);
    consoleInit(&top, 0, BgType_Text4bpp, BgSize_T_256x256, 22, 3, true, true);
    run();
    for (;;) {
        swiWaitForVBlank();
        scanKeys();
        unsigned keys = keysDown();
        if (keys & KEY_START)
            return 0;
        if (keys & KEY_A)
            run();
    }
}
