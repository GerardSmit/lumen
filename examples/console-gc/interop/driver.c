/* Independent programs share a host. interop.py prepends the exact
   import declarations from the compiled link reports. */
#include <stdint.h>

extern uint32_t counter_start(void);
extern uint32_t failed_start(void);
extern uint32_t graph_start(void);
extern uint32_t cycle_start(void);
extern double graph_read(double);
extern double graph_update(double);
extern double graph_shared(double);
extern uint32_t guard_add(double, double *);
extern uint32_t guard_read(double, double *);
extern uint32_t guard_broken(double, double *);
extern uint32_t guard_field(double, double *);
extern double before_field(double);
static volatile uint32_t order;

double host_order(double n) {
    order = 10 * order + (uint32_t)n;
    return n;
}
extern double counter_add(double x);
extern double counter_read(double x);
extern double counter_bytes(double x);
extern double counter_lengthResult(double x);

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
        /* UTF-8 bytes include an embedded zero. Return the largest uint32
           to catch a sign extension on the way back into a JS Number. */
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
    query_length = query;
    codes[0] = calls != 0 || counter_start() || counter_start() || calls != 1;
    codes[1] = counter_read(0) != 4 || counter_add(3) != 11 || counter_read(1) != 12;
    codes[2] = counter_start() || counter_add(-2) != 20 || calls != 3;
    codes[3] = failed_start() != 0x4c000211u || failed_start() != 0x4c000211u || calls != 4;
    guard lazy = {0, 0}, partial = {0, 0};
    unsigned attempts = 0;
    codes[4] = lumen_v1_initialize(&lazy, 1, attempt, &attempts) != 17 || attempts != 1 ||
               lumen_v1_initialize(&lazy, 1, attempt, &attempts) || attempts != 2 ||
               lumen_v1_initialize(&lazy, 1, attempt, &attempts) || attempts != 2;
    codes[5] = lumen_v1_initialize(&partial, 0, cycle, &partial) != 0;
    codes[6] = counter_read(1) != 21;
    codes[7] = byte_calls != 4 || counter_bytes(0) != 4294967297.0;
    codes[8] = order != 0 || graph_start() || graph_start() || order != 1234 ||
               graph_read(0) != 11;
    codes[9] = graph_update(7) != 8 || graph_read(1) != 20 ||
               graph_shared(2) != 10 || graph_read(0) != 20 || order != 1234;
    codes[10] = cycle_start() != 0x4c000211u || cycle_start() != 0x4c000211u || order != 12345;
    double value = -83.0;
    codes[11] = guard_add(3, &value) || value != 7 || guard_read(1, &value) ||
                value != 8 || guard_add(-2, &value) || value != 5;
    codes[12] = before_field(3) != 3 || guard_field(1, &value) || value != 10;
    value = -83.0;
    codes[13] = guard_broken(4, &value) != 0x80131534u || value != -83.0 ||
                guard_broken(4, &value) != 0x80131534u || value != -83.0;
    codes[14] = counter_lengthResult(0) == 3 && counter_add(1) == 41 &&
               counter_read(0) == 41 && calls == 5 ? 0 : 254;
    query_length = 0;
#if LUMEN_TEST_DEVICE
    *peak = lumen_test_peak();
#endif
    return 15;
}
