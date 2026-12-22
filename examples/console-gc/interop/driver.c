/* The C side of the generated module in interop.py. */
#include <stdint.h>

extern double call_sum(double, double);
extern uint32_t call_bytes(const uint8_t *, uint32_t);

typedef uint32_t (*sdk_query)(const char *, uint32_t);
static sdk_query query_length;
static volatile unsigned calls;

double host_sum(double a, double b) {
    ++calls;
    return a * 2 + b;
}

static volatile unsigned byte_calls;
uint32_t host_bytes(const uint8_t *p, uint32_t length) {
    ++byte_calls;
    if (length == 0) return 0;
    if (!p) return 1;
    if (length == 4) {
        /* UTF-8 bytes with an embedded zero. The largest result catches a sign extension on
           the way back. */
        return p[0] == 'A' && p[1] == 0 && p[2] == 0xc3 && p[3] == 0xa9 ? UINT32_MAX : 0;
    }
    return query_length((const char *)p, length);
}

typedef struct { uint32_t state, error; } guard;
typedef uint32_t (*body)(void *);
extern uint32_t lumen_v1_initialize(guard *, uint32_t retry, body, void *);
extern uint32_t lumen_v1_binding(guard *, uint32_t initialized);

static uint32_t attempt(void *p) {
    unsigned *count = p;
    return ++*count == 1 ? 17 : 0;
}

static uint32_t cycle(void *p) {
    guard *module = p;
    if (lumen_v1_initialize(module, 0, cycle, module)) return 1;
    if (lumen_v1_binding(module, 1)) return 2;
    return lumen_v1_binding(module, 0) != 0x4c000211u;
}

#if LUMEN_TEST_DEVICE
extern uint32_t lumen_test_peak(void);
unsigned lumen_test_cases(unsigned char *codes, sdk_query query, uint32_t *peak) {
#else
unsigned lumen_test_cases(unsigned char *codes, sdk_query query) {
#endif
    static const uint8_t mixed[] = {'A', 0, 0xc3, 0xa9};
    static const uint8_t text[] = {'a', 'b', 'c'};
    query_length = query;
    guard lazy = {0, 0}, partial = {0, 0};
    unsigned attempts = 0;
    codes[0] = lumen_v1_initialize(&lazy, 1, attempt, &attempts) != 17 || attempts != 1 ||
               lumen_v1_initialize(&lazy, 1, attempt, &attempts) || attempts != 2 ||
               lumen_v1_initialize(&lazy, 1, attempt, &attempts) || attempts != 2;
    codes[1] = lumen_v1_initialize(&partial, 0, cycle, &partial) != 0;
    codes[2] = calls != 0 || call_sum(4, 3) != 11 || call_sum(-0.5, 0.25) != -0.75 || calls != 2;
    codes[3] = call_bytes(mixed, 4) != UINT32_MAX || call_bytes(0, 0) != 0 || byte_calls != 2;
    codes[4] = call_bytes(text, 3) == 3 && byte_calls == 3 ? 0 : 254;
    query_length = 0;
#if LUMEN_TEST_DEVICE
    *peak = lumen_test_peak();
#endif
    return 5;
}
