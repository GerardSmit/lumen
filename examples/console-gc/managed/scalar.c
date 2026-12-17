/* Same inputs, result check and return convention as managed_measure. */
#include <stdint.h>
extern double scalar_sum(double, double);
uint32_t scalar_measure(void) {
    return scalar_sum(1.5, 2.25) == 3.75 ? 0 : 3;
}
