/* This translation unit is linked with the native AOT caller. The test
   keeps a borrowed dispatch root only while Rust holds the image alive. */
#include <stdint.h>
#include <stddef.h>

extern double native_update(double);
#ifdef LUMEN_PACKED
#ifdef LUMEN_RELOAD
extern uint32_t lumen_packet_reload(const uint8_t *const *, size_t, uint8_t *, double (*)(const void *));
#define lumen_packet_value lumen_packet_version_value
#else
extern uint32_t lumen_packet_probe(const uint8_t *, size_t, uint8_t *, double (*)(const void *));
#endif
extern double lumen_packet_value(const void *, double);
static const void *active;

double host_update_slot(double x) {
    return lumen_packet_value(active, x);
}

static double invoke(const void *module) {
    active = module;
    double result = native_update(4.0);
    active = NULL;
    return result;
}

unsigned lumen_test_cases(unsigned char *codes) {
#ifdef LUMEN_RELOAD
    return lumen_packet_reload(versions, sizeof(version_1), codes, invoke);
#else
    return lumen_packet_probe(kernel, sizeof(kernel), codes, invoke);
#endif
}
#else
/* Same native entry and SDK shell with the numeric operation in C. */
double host_update_slot(double x) {
    return x * 3.0 + 5.0 + 1.0;
}

unsigned lumen_test_cases(unsigned char *codes) {
    codes[0] = native_update(4.0) == 42.0 ? 0 : 252;
    return 1;
}
#endif
