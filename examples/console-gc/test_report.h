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
extern unsigned lumen_test_cases(unsigned char *codes);
#endif

/* Kept in writable memory for headless emulator state readers. A complete
   text record is also sent to the SDK's debug stream when available. */
static volatile char lumen_test_output[46];

static uint32_t zero_ticks(void) { return 0; }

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
        result = lumen_benchmark_small(&stats, zero_ticks);
    } else
#else
    (void)small;
#endif
    {
        result = lumen_benchmark(&stats, zero_ticks);
    }
    if (result)
        return (unsigned char)result;
    if (stats.peak_live != peak)
        return 8;
    if (stats.collections != passes)
        return 9;
    return 0;
}

static void lumen_report(void) {
    unsigned char codes[64];
    unsigned count = 0;
    for (unsigned i = 0; i < 64; ++i)
        codes[i] = 255;
    codes[0] = (unsigned char)lumen_gc_probe();
    if (!codes[0])
        codes[1] = (unsigned char)lumen_arena_example();
    if (!codes[1])
        codes[2] = test_loop(0);
    count = 3;
#if defined(LUMEN_GBA) || defined(LUMEN_MD)
    if (!codes[2])
        codes[count] = test_loop(1);
    ++count;
#endif
#if LUMEN_EXTRA_CASES
    count += lumen_test_cases(codes + count);
#endif
#if LUMEN_TEST_FAULT
    codes[LUMEN_TEST_FAULT - 1] = 254;
#endif
    /* 18 bytes fill a 12 by 12 grid. A set bit means the case really
       completed successfully. Zero-filled storage cannot mean success. */
    /* A partially initialized byte array can induce unaligned longword
       clears on m68k. Fill the entire buffer, then set the header bytes. */
    unsigned char data[18] = {0};
    data[0] = 0xa7;
    data[1] = 1;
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
}
#endif
