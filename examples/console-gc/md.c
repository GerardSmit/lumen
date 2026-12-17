#include <genesis.h>
#include "benchmark.h"

/* SGDK has its own memory APIs. Only these four module entry points use
   the SDK-facing ABI. Keep the 68000 LLVM memory helpers private. */
extern uint32_t lumen_gc_probe(void);
extern uint32_t lumen_arena_example(void);
static uint32_t ticks(void) { return getSubTick(); }

#ifdef LUMEN_TESTS
#define LUMEN_LINE(y, line) VDP_drawText(line, 4, (y) + 4)
#define LUMEN_TEST_HALT() for (;;) SYS_doVBlankProcess()
#define LUMEN_TEST_STACK (4 * 1024)
#include "test_report.h"
#endif

static void number(u16 y, const char *label, u32 value) {
    char text[12];
    uintToStr(value, text, 1);
    VDP_drawText(label, 3, y);
    VDP_drawText(text, 27, y);
}

static void scene(bool small) {
    VDP_clearPlane(BG_A, TRUE);
    VDP_drawText("LUMEN GC     /     MEGA DRIVE", 3, 2);
    VDP_drawText("Running native scene", 3, 5);
    SYS_doVBlankProcess();
    struct lumen_measurements stats = {0};
    u32 probe = lumen_gc_probe();
    u32 arena = probe ? 99 : lumen_arena_example();
    int result = 99;
    if (!arena)
        result = small ? lumen_benchmark_small(&stats, ticks) : lumen_benchmark(&stats, ticks);
    VDP_drawText(result ? "Native scene   FAIL " : "Native scene   PASS ", 3, 5);
    number(7, "Probe", probe);
    number(8, "Scene reload", arena);
    number(9, "Loop", result);
    VDP_drawText(small ? "4 actors    /   180 updates" : "96 actors   /   180 updates", 3, 12);
    number(14, "Peak live boxes", stats.peak_live);
    number(15, "Collections", stats.collections);
    VDP_drawText("Time in SGDK subticks", 3, 18);
    number(20, "Longest probe", stats.max_probe);
    number(21, "Longest finish", stats.max_finish);
    number(22, "Longest update", stats.max_frame);
    number(23, "Scene unload", stats.unload);
    VDP_drawText("A  Small scene     B  Stress", 3, 25);
}

int main(bool hard_reset) {
    (void)hard_reset;
#ifdef LUMEN_TESTS
    lumen_report();
    for (;;)
        SYS_doVBlankProcess();
#endif
    scene(TRUE);
    u16 previous = 0;
    for (;;) {
        SYS_doVBlankProcess();
        u16 buttons = JOY_readJoypad(JOY_1);
        u16 pressed = buttons & ~previous;
        if (pressed & (BUTTON_A | BUTTON_B))
            scene((pressed & BUTTON_A) != 0);
        previous = buttons;
    }
}
