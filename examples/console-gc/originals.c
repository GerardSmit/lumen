/* Calls in the original scripts go to this numeric harness import.
   The comparator is shared with the scalar differential tests. */
#include <stdint.h>
#include "cases/driver.h"

static unsigned assertions, first_failure, verify_literal, bad_span;

uint32_t reference_same_value(double actual, double expected, const uint8_t *message, uint32_t length) {
    ++assertions;
    if (verify_literal) {
        static const uint8_t expected_bytes[] = { 'O', 'K', 0, 0xc3, 0xa9 };
        unsigned n = assertions == 1 ? sizeof(expected_bytes) : 0;
        if (length != n) bad_span = 1;
        else for (unsigned i = 0; i < n; ++i)
            if (message[i] != expected_bytes[i]) bad_span = 1;
    }
    if (!equal_F64((Word){.F64=actual}, (Word){.F64=expected}, 0) && !first_failure)
        first_failure = assertions;
    return 0;
}

typedef double (*Entry)(void);

static unsigned check_entry(Entry run, unsigned count, unsigned expected_failure) {
    assertions = first_failure = bad_span = 0;
    verify_literal = expected_failure == 2;
    double completion = run();
    if (bad_span || completion != 0 || assertions != count) return 254;
    if (first_failure == expected_failure) return 0;
    return first_failure && first_failure < 253 ? first_failure : 253;
}

/* DECLARATIONS */

unsigned lumen_test_cases(unsigned char *codes) {
    unsigned n = 0;
    /* CHECKS */
    return n;
}
