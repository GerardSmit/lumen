/* Lightweight SDK entry points for the same native benchmark.
   Each platform supplies a timer, a text console and two controls. */
#ifdef LUMEN_PSP
#define lumen_gc_probe psp_gc_probe
#define lumen_arena_example psp_arena_example
#define lumen_benchmark psp_benchmark
#endif
#include "benchmark.h"
#include "console_gc.h"
#include <stdio.h>

#if defined(LUMEN_GBA)
#include <gba.h>
#define DEVICE "GBA"
#define PRINT iprintf
static int small = 1;

static uint32_t ticks(void) {
    /* Timer 1 counts overflows of the CPU clock in timer 0. */
    unsigned high, low;
    do {
        high = REG_TM1CNT_L;
        low = REG_TM0CNT_L;
    } while (high != REG_TM1CNT_L);
    return (high << 16) | low;
}

static unsigned microseconds(uint32_t interval) {
    return (unsigned)(((uint64_t)interval * 1000000) >> 24);
}

static void init(void) {
    irqInit();
    irqEnable(IRQ_VBLANK);
    consoleDemoInit();
    REG_TM0CNT = REG_TM1CNT = 0;
    REG_TM1CNT_H = TIMER_START | TIMER_COUNT;
    REG_TM0CNT_H = TIMER_START;
}

static int again(void) {
    for (;;) {
        VBlankIntrWait();
        scanKeys();
        unsigned keys = keysDown();
        if (keys & (KEY_A | KEY_B)) {
            small = (keys & KEY_A) != 0;
            return 1;
        }
    }
}

#elif defined(LUMEN_3DS)
#include <3ds.h>
#define DEVICE "Nintendo 3DS"
#define PRINT printf
#define REPEAT "A"

static uint32_t ticks(void) {
    return (uint32_t)svcGetSystemTick();
}

static unsigned microseconds(uint32_t interval) {
    return (unsigned)((uint64_t)interval * 1000000 / SYSCLOCK_ARM11);
}

static void init(void) {
    gfxInitDefault();
    consoleInit(GFX_TOP, NULL);
}

static int again(void) {
    while (aptMainLoop()) {
        gfxFlushBuffers();
        gfxSwapBuffers();
        gspWaitForVBlank();
        hidScanInput();
        unsigned keys = hidKeysDown();
        if (keys & KEY_START)
            return 0;
        if (keys & KEY_A)
            return 1;
    }
    return 0;
}

#elif defined(LUMEN_PSP)
#include <pspkernel.h>
#include <pspdebug.h>
#include <pspctrl.h>
#include <pspdisplay.h>
PSP_MODULE_INFO("Lumen GC", PSP_MODULE_USER, 1, 0);
PSP_MAIN_THREAD_ATTR(PSP_THREAD_ATTR_USER | PSP_THREAD_ATTR_VFPU);
#define DEVICE "PSP"
#define PRINT pspDebugScreenPrintf
#define REPEAT "X"

static uint32_t ticks(void) {
    return sceKernelGetSystemTimeLow();
}

static unsigned microseconds(uint32_t interval) {
    return interval;
}

static void init(void) {
    pspDebugScreenInit();
}

static int again(void) {
    static unsigned held;
    for (;;) {
        SceCtrlData pad = {0};
        sceDisplayWaitVblankStart();
        sceCtrlPeekBufferPositive(&pad, 1);
        unsigned pressed = pad.Buttons & ~held;
        held = pad.Buttons;
        if (pressed & PSP_CTRL_START)
            return 0;
        if (pressed & PSP_CTRL_CROSS)
            return 1;
    }
}

#elif defined(LUMEN_VITA)
#include <psp2/ctrl.h>
#include <psp2/display.h>
#include <psp2/kernel/processmgr.h>
#include <debugScreen.h>
#include <stdlib.h>
#define DEVICE "PS Vita"
#define PRINT psvDebugScreenPrintf
#define REPEAT "X"

static uint32_t ticks(void) {
    return sceKernelGetProcessTimeLow();
}

static unsigned microseconds(uint32_t interval) {
    return interval;
}

/* Scale the SDK's 8-pixel type for the Vita's 960x544 display.
   The debug font belongs to the host, outside the measured scene. */
static PsvDebugScreenFont *display_font;
static void init(void) {
    psvDebugScreenInit();
    display_font = psvDebugScreenScaleFont2x(psvDebugScreenGetFont());
    if (display_font)
        psvDebugScreenSetFont(display_font);
}

static int again(void) {
    static unsigned held;
    for (;;) {
        SceCtrlData pad = {0};
        sceDisplayWaitVblankStart();
        sceCtrlPeekBufferPositive(0, &pad, 1);
        unsigned pressed = pad.buttons & ~held;
        held = pad.buttons;
        if (pressed & SCE_CTRL_START)
            return 0;
        if (pressed & SCE_CTRL_CROSS)
            return 1;
    }
}
#else
#error "Choose a handheld in sdk.py"
#endif

#ifdef LUMEN_TESTS
#define LUMEN_LINE(y, line) PRINT("%s\n", line)
#ifdef LUMEN_3DS
#define LUMEN_LOG(text) svcOutputDebugString(text, 44)
#elif defined(LUMEN_VITA)
#include <psp2/kernel/clib.h>
#define LUMEN_LOG(text) sceClibPrintf("%s", text)
#elif defined(LUMEN_PSP)
#include <pspiofilemgr.h>
#define LUMEN_LOG(text) sceIoWrite(1, text, 44)
#endif
#define LUMEN_TEST_HALT() while (again()) {}
#ifdef LUMEN_GBA
#define LUMEN_THREAD_STACK (16 * 1024)
#else
#define LUMEN_THREAD_STACK (256 * 1024)
#endif
#define LUMEN_TEST_STACK (LUMEN_THREAD_STACK * 3 / 4)
#include "test_report.h"
#endif

static void run(void) {
#ifdef LUMEN_PSP
    pspDebugScreenClear();
#else
    PRINT("\x1b[2J\x1b[H");
#endif
    PRINT("\n Lumen GC  /  " DEVICE "\n");
    PRINT(" Native LLVM benchmark\n\n");
    unsigned probe = lumen_gc_probe();
    unsigned arena = probe ? 0 : lumen_arena_example();
    if (probe || arena) {
        PRINT(" FAILED  %s code %u\n", probe ? "probe" : "arena", probe ? probe : arena);
        return;
    }
    PRINT(" 256 objects and reloads OK\n");
    struct lumen_measurements stats;
    unsigned actors = LUMEN_ACTORS, temporaries = LUMEN_TEMPORARIES;
    int result;
#ifdef LUMEN_GBA
    if (small) {
        actors = LUMEN_SMALL_ACTORS;
        temporaries = LUMEN_SMALL_TEMPORARIES;
        result = lumen_benchmark_small(&stats, ticks);
    } else
#endif
    {
        result = lumen_benchmark(&stats, ticks);
    }
    if (result) {
        PRINT(" FAILED  benchmark code %d\n", result);
        return;
    }
    PRINT(" PASS   %u frames, %u actors\n", LUMEN_FRAMES, actors);
    PRINT(" %u new cycles per frame\n\n", temporaries);
    PRINT(" Peak live boxes   %7u\n", (unsigned)stats.peak_live);
    PRINT(" Collections       %7u\n\n", (unsigned)stats.collections);
    PRINT(" Max step       %8u us\n", microseconds(stats.max_probe));
    PRINT(" Max finish     %8u us\n", microseconds(stats.max_finish));
    PRINT(" Max frame      %8u us\n", microseconds(stats.max_frame));
    PRINT(" Unload         %8u us\n\n", microseconds(stats.unload));
#ifdef LUMEN_GBA
    PRINT(" A  Small      B  Stress\n");
#else
    PRINT(" " REPEAT "  Run again   START  Exit\n");
#endif
}

#ifdef LUMEN_TESTS
#if defined(LUMEN_3DS)
u32 __stacksize__ = LUMEN_THREAD_STACK;
#elif defined(LUMEN_VITA)
unsigned int sceUserMainThreadStackSize = LUMEN_THREAD_STACK;
#elif defined(LUMEN_PSP)
PSP_MAIN_THREAD_STACK_SIZE_KB(LUMEN_THREAD_STACK / 1024);
#endif
#endif

int main(void) {
    init();
#ifdef LUMEN_TESTS
#if defined(LUMEN_3DS) || defined(LUMEN_VITA)
    /* The language ABI expects gradual underflow, including for the
       smallest binary64 input. Scope the change to this test run. */
    uint32_t fpscr;
    __asm__ volatile ("vmrs %0, fpscr" : "=r"(fpscr));
    __asm__ volatile ("vmsr fpscr, %0" : : "r"(fpscr & ~(1u << 24)) : "memory");
#endif
    lumen_report();
#if defined(LUMEN_3DS) || defined(LUMEN_VITA)
    __asm__ volatile ("vmsr fpscr, %0" : : "r"(fpscr) : "memory");
#endif
    while (again()) {}
    return 0;
#endif
    do {
        run();
    } while (again());
#if defined(LUMEN_3DS)
    gfxExit();
#elif defined(LUMEN_VITA)
    psvDebugScreenFinish();
    if (display_font) {
        free(display_font->glyphs);
        free(display_font);
    }
    sceKernelExitProcess(0);
#elif defined(LUMEN_PSP)
    sceKernelExitGame();
#endif
    return 0;
}
