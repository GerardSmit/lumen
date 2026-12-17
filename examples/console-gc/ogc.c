/* GameCube and Wii use the same GC archive and different libogc startup. */
#include <gccore.h>
#include <ogc/lwp_watchdog.h>
#include <stdio.h>
#ifdef HW_RVL
#include <wiiuse/wpad.h>
#define PLATFORM "Wii"
#define QUIT_KEY "HOME"
#else
#define PLATFORM "GameCube"
#define QUIT_KEY "START"
#endif
#include "benchmark.h"
#include "console_gc.h"

#ifdef LUMEN_TESTS
#define LUMEN_LINE(y, line) printf("%s\n", line)
#define LUMEN_LOG(text) SYS_Report("%s", text)
#define LUMEN_TEST_HALT() do { fflush(stdout); for (;;) VIDEO_WaitVSync(); } while (0)
#define LUMEN_TEST_CLOCK gettick
#define LUMEN_TEST_STACK (96 * 1024)
#include "test_report.h"
#endif

static void run(void) {
    printf("\x1b[2J\x1b[3;4H\x1b[36;1mLUMEN   /   NATIVE GC        " PLATFORM "\x1b[0m\n\n");
    printf("    PowerPC 750    LLVM    36 KiB arena    32 KiB slab\n\n");
    fflush(stdout);

    unsigned probe = lumen_gc_probe();
    unsigned arena = probe ? 0 : lumen_arena_example();
    if (probe || arena) {
        printf("    FAILED   %s code %u\n", probe ? "probe" : "arena", probe ? probe : arena);
        return;
    }
    printf("    256 objects and two scene reloads OK\n");
    struct lumen_measurements stats;
    int status = lumen_benchmark(&stats, gettick);
    if (status) {
        printf("    FAILED   benchmark code %d\n", status);
        return;
    }
    printf("\n    \x1b[32;1mPASS\x1b[0m   %u updates   %u actors   %u cycles per update\n\n",
           LUMEN_FRAMES, LUMEN_ACTORS, LUMEN_TEMPORARIES);
    printf("    Peak live objects       %7u\n", (unsigned)stats.peak_live);
    printf("    Completed collections   %7u\n\n", (unsigned)stats.collections);
    printf("    Longest step            %7u us\n", (unsigned)ticks_to_microsecs(stats.max_probe));
    printf("    Longest finishing step  %7u us\n", (unsigned)ticks_to_microsecs(stats.max_finish));
    printf("    Longest frame           %7u us\n", (unsigned)ticks_to_microsecs(stats.max_frame));
    printf("    Scene unload            %7u us\n", (unsigned)ticks_to_microsecs(stats.unload));
    printf("\n    Frame time includes game logic and GC only.\n\n");
    printf("    A   Run again        " QUIT_KEY "   Exit\n");
    fflush(stdout);
}

int main(void) {
    VIDEO_Init();
#ifdef HW_RVL
    WPAD_Init();
#else
    PAD_Init();
#endif
    GXRModeObj *mode = VIDEO_GetPreferredMode(NULL);
    void *buffer = MEM_K0_TO_K1(SYS_AllocateFramebuffer(mode));
    console_init(buffer, 20, 20, mode->fbWidth, mode->xfbHeight, mode->fbWidth * VI_DISPLAY_PIX_SZ);
    VIDEO_Configure(mode);
    VIDEO_SetNextFramebuffer(buffer);
    VIDEO_SetBlack(false);
    VIDEO_Flush();
    VIDEO_WaitVSync();
    if (mode->viTVMode & VI_NON_INTERLACE)
        VIDEO_WaitVSync();

#ifdef LUMEN_TESTS
    /* Startup can leave FPSCR[NI] set. The test vectors include IEEE
       subnormals, so restore gradual underflow for the guest and put the
       SDK's floating-point state back before continuing its event loop. */
    double fpscr;
    __asm__ volatile ("mffs %0\n\tmtfsb0 29" : "=f"(fpscr) : : "memory");
    lumen_report();
    __asm__ volatile ("mtfsf 255,%0" : : "f"(fpscr) : "memory");
    fflush(stdout);
    for (;;)
        VIDEO_WaitVSync();
#endif
    run();
    for (;;) {
        VIDEO_WaitVSync();
#ifdef HW_RVL
        WPAD_ScanPads();
        unsigned keys = WPAD_ButtonsDown(0);
        int quit = keys & WPAD_BUTTON_HOME;
        int repeat = keys & WPAD_BUTTON_A;
#else
        PAD_ScanPads();
        unsigned keys = PAD_ButtonsDown(0);
        int quit = keys & PAD_BUTTON_START;
        int repeat = keys & PAD_BUTTON_A;
#endif
        if (quit)
            return 0;
        if (repeat)
            run();
    }
}
