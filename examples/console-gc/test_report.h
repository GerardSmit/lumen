/* One test batch. The SDK supplies LUMEN_LINE(row, text) and optionally
   LUMEN_LOG(text). Keep report bytes independent of native byte order.
   The host verifies the image hash, batch identity, length and check bytes
   before accepting a single result. See results.py. */
#ifndef LUMEN_TEST_REPORT_H
#define LUMEN_TEST_REPORT_H

#include "test_config.h"

#if LUMEN_EXTRA_CASES
#ifdef LUMEN_PSP
#define lumen_test_cases psp_test_cases
#elif defined(LUMEN_N64)
#define lumen_test_cases n64_test_cases
#endif
#if LUMEN_TEST_SDK
#include "test_sdk.h"
#elif LUMEN_TEST_SITE
extern unsigned lumen_test_cases(unsigned char *codes,
    void (*report)(unsigned, const void *, const void *, const void *));
#elif LUMEN_TEST_HEAP
/* Address and size of the memory left over, and the native stack in bytes. */
extern unsigned lumen_test_cases(unsigned char *codes, const uint32_t *heap);
#elif LUMEN_TEST_TRAP
extern unsigned lumen_test_cases(unsigned char *codes, void (*report)(unsigned));
#else
extern unsigned lumen_test_cases(unsigned char *codes);
#endif
#endif

/* Kept in writable memory for headless emulator state readers. A complete
   text record is also sent to the SDK's debug stream when available. */
static volatile char lumen_test_output[46];

#if LUMEN_TEST_DEVICE
#include "device.h"
#else
static uint32_t zero_ticks(void) { return 0; }
#ifdef LUMEN_TEST_CLOCK
#undef LUMEN_TEST_CLOCK
#endif
#define LUMEN_TEST_CLOCK zero_ticks
#define device_end_stage() ((void)0)
#endif

#if LUMEN_TEST_HEAP
#include <stdlib.h>
/* The SDK keeps a part of its heap for the report. */
static const uint32_t *spare_memory(void) {
    static uint32_t heap[3];
    size_t bytes = 16u << 20;
    /* Without volatile a compiler may drop an allocation that is freed at once and take it for granted. */
    void *volatile block;
    while (!(block = malloc(bytes + bytes / 8)) && bytes > 4096) bytes -= bytes / 8;
    free(block);
    block = malloc(bytes);
    heap[0] = (uint32_t)(uintptr_t)block;
    heap[1] = block ? (uint32_t)bytes : 0;
    heap[2] = LUMEN_TEST_STACK;
    return heap;
}
#endif

static unsigned char test_loop(int small) {
    struct lumen_measurements stats = {0};
    unsigned peak = 136, passes = 45;
    int result;
#if defined(LUMEN_GBA) || defined(LUMEN_MD)
    if (small) {
#ifdef LUMEN_GBA
        peak = 48;
        passes = 60;
#else
        peak = 6;
        passes = 90;
#endif
        result = lumen_benchmark_small(&stats, LUMEN_TEST_CLOCK);
    } else
#else
    (void)small;
#endif
    {
        result = lumen_benchmark(&stats, LUMEN_TEST_CLOCK);
    }
#if LUMEN_TEST_DEVICE
    device_max(&device_poll, stats.max_probe);
    device_max(&device_finish, stats.max_finish);
    device_max(&device_frame, stats.max_frame);
#endif
    if (result)
        return (unsigned char)result;
    if (stats.peak_live != peak)
        return 8;
    if (stats.collections != passes)
        return 9;
    return 0;
}

static void lumen_publish(unsigned char *codes, unsigned count, unsigned trap);

#if LUMEN_TEST_SITE
static uint32_t site_pc, site_ra, site_base;
#endif
#if LUMEN_TEST_SITE || LUMEN_TEST_DEVICE
/* The caller may relocate. Record a signed offset from a named export,
   and retain both native addresses for development builds. */
static volatile uint32_t lumen_test_build_id = LUMEN_TEST_ID;
static void site_line(int y, char a, uint32_t x, char b, uint32_t z) {
    char text[46] = {0};
    (void)y;
    const char *digits = "0123456789ABCDEF";
    text[0] = a;
    text[1] = text[10] = text[12] = ' ';
    text[11] = b;
    for (unsigned i = 0; i < 8; ++i) {
        text[9-i] = digits[(x >> (4*i)) & 15];
        text[20-i] = digits[(z >> (4*i)) & 15];
    }
    LUMEN_LINE(y, text);
#ifdef LUMEN_LOG
    text[21] = '\n';
    LUMEN_LOG(text);
#endif
}
#endif

#if LUMEN_TEST_TRAP
static unsigned char trap_cases[32];
static void trap_report(unsigned code) {
    trap_cases[LUMEN_TEST_COUNT - 1] = code == LUMEN_TEST_TRAP ? 0 : 253;
    lumen_publish(trap_cases, LUMEN_TEST_COUNT, code);
    LUMEN_TEST_HALT();
    for (;;) {}
}
#endif

#if LUMEN_TEST_SITE
static void site_report(unsigned code, const void *pc, const void *ra, const void *base) {
    site_pc = (uint32_t)(__UINTPTR_TYPE__)pc;
    site_ra = (uint32_t)(__UINTPTR_TYPE__)ra;
    site_base = (uint32_t)(__UINTPTR_TYPE__)base;
    uint32_t delta = site_pc - site_base;
    if (!site_pc || !site_ra || !site_base || delta + 0x800000u >= 0x1000000u)
        trap_cases[LUMEN_TEST_COUNT - 2] = 252;
    trap_report(code);
}
#endif

#if LUMEN_TEST_DEVICE
static void run_device_probes(void) {
    unsigned char *codes = device_codes;
#else
static void lumen_report(void) {
#if LUMEN_TEST_TRAP
    unsigned char *codes = trap_cases;
#else
    unsigned char codes[64];
#endif
#endif
    unsigned count = 0;
    for (unsigned i = 0; i < LUMEN_TEST_COUNT; ++i)
        codes[i] = 255;
    codes[0] = (unsigned char)lumen_gc_probe();
    device_end_stage();
    if (!codes[0])
        codes[1] = (unsigned char)lumen_arena_example();
    device_end_stage();
    if (!codes[1])
        codes[2] = test_loop(0);
    device_end_stage();
    count = 3;
#if defined(LUMEN_GBA) || defined(LUMEN_MD)
    if (!codes[2])
        codes[count] = test_loop(1);
    device_end_stage();
    ++count;
#endif
#if LUMEN_TEST_TRAP
#if LUMEN_TEST_SITE
    lumen_test_cases(codes + count, site_report);
#else
    lumen_test_cases(codes + count, trap_report);
#endif
    /* Returning without the expected trap is a failure. */
    trap_report(0);
#elif LUMEN_TEST_DEVICE
    count += lumen_test_cases(codes + count, LUMEN_SDK_QUERY, &device_peak);
    device_end_stage();
#elif LUMEN_TEST_SDK
    count += lumen_test_cases(codes + count, LUMEN_SDK_QUERY);
#elif LUMEN_TEST_HEAP
    count += lumen_test_cases(codes + count, spare_memory());
#elif LUMEN_EXTRA_CASES
    count += lumen_test_cases(codes + count);
#endif
#if LUMEN_TEST_DEVICE
    device_count = count;
}

static void lumen_report(void) {
    device_measure(run_device_probes);
    lumen_publish(device_codes, device_count, 0);
#else
    lumen_publish(codes, count, 0);
#endif
}

static void lumen_publish(unsigned char *codes, unsigned count, unsigned trap) {
#if LUMEN_TEST_FAULT
    codes[LUMEN_TEST_FAULT - 1] = 254;
#endif
    /* 18 bytes fill a 12 by 12 grid. A set bit means the case really
       completed successfully. Zero-filled storage cannot mean success. */
    /* A partially initialized byte array can induce unaligned longword
       clears on m68k. Fill the entire buffer, then set the header bytes. */
    unsigned char data[18] = {0};
    data[0] = 0xa7;
#if LUMEN_TEST_TRAP
#if LUMEN_TEST_SITE
    data[1] = 3;
    uint32_t delta = site_pc - site_base;
    data[9] = (unsigned char)(delta >> 16);
    data[10] = (unsigned char)(delta >> 8);
    data[11] = (unsigned char)delta;
#else
    data[1] = 2;
#endif
    data[12] = (unsigned char)(trap >> 24);
    data[13] = (unsigned char)(trap >> 16);
    data[14] = (unsigned char)(trap >> 8);
    data[15] = (unsigned char)trap;
#else
    (void)trap;
    data[1] = 1;
#endif
    data[2] = (unsigned char)(LUMEN_TEST_ID >> 24);
    data[3] = (unsigned char)(LUMEN_TEST_ID >> 16);
    data[4] = (unsigned char)(LUMEN_TEST_ID >> 8);
    data[5] = (unsigned char)LUMEN_TEST_ID;
    data[6] = (unsigned char)count;
    for (unsigned i = 0; i < count && i < 64; ++i) {
        if (!codes[i])
            data[8 + i / 8] |= 1u << (i % 8);
        else if (!data[7])
            data[7] = codes[i];
    }
    for (unsigned i = 0; i < 16; ++i) {
        data[16] += data[i];
        data[17] += (i + 1) * data[i];
    }
    char text[46];
    for (unsigned i = 0; i < 7; ++i)
        text[i] = "LUMEN1:"[i];
    const char *hex = "0123456789ABCDEF";
    for (unsigned i = 0; i < 18; ++i) {
        text[7 + 2 * i] = hex[data[i] >> 4];
        text[8 + 2 * i] = hex[data[i] & 15];
    }
    text[43] = '\n';
    text[44] = text[45] = 0;
    /* Publish the prefix last, including on a second invocation. */
    lumen_test_output[0] = 0;
    for (unsigned i = 45; i > 0; --i)
        lumen_test_output[i] = text[i];
    lumen_test_output[0] = text[0];
#ifdef LUMEN_LOG
    LUMEN_LOG(text);
#endif
    /* Each X is one lit cell. A complete border calibrates the screen
       reader without OCR, font templates or hardcoded pixel coordinates. */
    for (int y = 0; y < 14; ++y) {
        char line[28];
        for (int x = 0; x < 14; ++x) {
            int bit = (y - 1) * 12 + x - 1;
            int lit = x == 0 || y == 0 || x == 13 || y == 13 ||
                      (data[bit / 8] & (1u << (bit % 8)));
            line[2 * x] = lit ? 'X' : ' ';
            line[2 * x + 1] = ' ';
        }
        line[27] = 0;
        LUMEN_LINE(y, line);
    }
#if LUMEN_TEST_SITE
    site_line(14, 'T', trap, 'I', lumen_test_build_id);
    site_line(15, 'P', site_pc, 'R', site_ra);
    site_line(16, 'B', site_base, 'D', delta);
#elif LUMEN_TEST_DEVICE
    /* Capture this block with the grid. C detects transcription errors.
       These are raw device ticks. Never compare frequencies across SDKs. */
    uint32_t id = lumen_test_build_id;
    uint32_t check = id ^ device_stage ^ device_peak ^ device_stack_used ^
                     device_poll ^ device_finish ^ device_frame;
    site_line(14, 'I', id, 'T', device_stage);
    site_line(15, 'M', device_peak, 'S', device_stack_used);
    site_line(16, 'P', device_poll, 'F', device_finish);
    site_line(17, 'D', device_frame, 'C', check);
#endif
}
#endif
