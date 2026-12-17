/* C side of the generated LLVM contract. All calls, including the
   identity return, cross a separately compiled object boundary. */
#include <stdint.h>

extern unsigned test_read(void *, unsigned, double *);
extern void test_fields(void *);
extern double test_sqrt(double);
extern double test_floor(double);
extern double test_even(double);
extern double test_fmod(double, double);
extern double test_pow(double, double);
extern double test_sin(double);
extern double test_cos(double);
extern void test_trap(void);
extern void lumen_set_trap_reporter(void (*report)(unsigned));

unsigned test_context = 0x13572468;
static unsigned handle;
static double *expected_out;
static unsigned forwards;

void *test_forward(void *p) {
    ++forwards;
    return p;
}

unsigned test_array_get_f64(void *context, void *array, unsigned index, double *out) {
    if (context != &test_context || test_context != 0x13572468 || array != &handle || out != expected_out)
        return 0xe1;
    if (index != 0x12345678)
        return 0x87654321;
    *out = -123.25;
    return 0;
}

/* Compare finite results, rejecting NaNs on either side. */
static int near(double actual, double expected) {
    return actual >= expected - 1e-14 && actual <= expected + 1e-14;
}

unsigned lumen_test_cases(unsigned char *codes, void (*report)(unsigned)) {
    double out = 42.0;
    expected_out = &out;
    codes[0] = test_read(&handle, 0x12345678, &out) || out != -123.25 || forwards != 1;
    codes[1] = test_read(&handle, 0xffffffff, &out) != 0x87654321 || out != -123.25 || forwards != 2;
    struct __attribute__((packed, aligned(8))) { unsigned tag; double x; double y; } fields;
    fields.tag = 123;
    fields.x = 2.5;
    fields.y = -4.25;
    test_fields(&fields);
    codes[2] = fields.x != -1.75 || fields.y != -4.25 || fields.tag != 123;
    union { double x; uint64_t bits; } zero;
    zero.x = test_sqrt(-0.0);
    codes[3] = test_sqrt(6.25) != 2.5 || test_floor(-1.25) != -2 || test_even(2.5) != 2
             || test_even(-3.5) != -4 || zero.bits != UINT64_C(0x8000000000000000);
    codes[4] = test_fmod(-5.5, 2.0) != -1.5 || test_pow(-2.0, 3.0) != -8.0
             || !near(test_sin(0.75), 0.6816387600233341) || !near(test_cos(-0.75), 0.7316888688738209);
    lumen_set_trap_reporter(report);
    test_trap();
    return 6;
}
