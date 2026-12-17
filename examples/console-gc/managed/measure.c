#include "private.h"

/* This entry point runs with a fault-injecting allocator on a CPU model.
   A refused request at any site must return 1, without leaks or a panic. */
uint32_t managed_measure(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    double out = -83.0;
    Status status = array_sum(ctx, 1.5, 2.25, &out);
    unsigned result;
    if (status == RESOURCE) {
        result = out == -83.0 && lumen_v1_take_error(ctx) == ALLOCATION ? 1 : 2;
    } else {
        result = !status && out == 3.75 && !lumen_v1_take_error(ctx) ? 0 : 3;
    }
    return lumen_v1_context_close(ctx) ? 4 : result;
}
