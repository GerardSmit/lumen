/* Run the same ABI and math vectors against the host C ABI and libm.
   The emulator tests always link the Rust archive's trap implementation. */
#include <stdio.h>
#include <stdlib.h>
#include "contract.c"

static unsigned char results[6] = {255,255,255,255,255,255};
static void (*reporter)(unsigned);

void lumen_set_trap_reporter(void (*report)(unsigned)) { reporter = report; }

void lumen_trap(unsigned code) {
    if (reporter)
        reporter(code);
    abort();
}

static void report(unsigned code) {
    results[5] = code != 0x4c00010f;
    for (unsigned i = 0; i < 6; ++i) {
        if (results[i]) {
            fprintf(stderr, "host check %u failed with %u\n", i, results[i]);
            exit(1);
        }
    }
    printf("{\"passed\":6,\"trap\":%u}\n", code);
    exit(0);
}

int main(void) {
    lumen_test_cases(results, report);
    return 1;
}
