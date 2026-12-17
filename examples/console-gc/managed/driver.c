#include "private.h"

static unsigned observations;
static Status observe(uint32_t live, uint32_t owners) {
    ++observations;
    return live == 1 && owners == 1 ? 0 : 7;
}

static Status deny(uint32_t live, uint32_t owners) {
    return live == 1 && owners == 1 ? 9 : 8;
}

static unsigned clean(Context *ctx, unsigned expected) {
    Metrics m;
    return lumen_v1_poll(ctx) || lumen_v1_metrics(ctx, &m) ||
           m.owners || m.live || m.allocations != expected || m.releases != expected;
}

unsigned lumen_test_cases(unsigned char *codes) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 0;
    double out = -83.0;
    Metrics m;
    static const double vectors[][3] = {
        /* HOSTED_VECTORS */
    };
    codes[0] = 0;
    for (unsigned i = 0; i < sizeof vectors / sizeof vectors[0]; ++i) {
        if (array_sum(ctx, vectors[i][0], vectors[i][1], &out) || out != vectors[i][2] || clean(ctx, i+1))
            codes[0] = 1;
    }
    if (lumen_v1_context_close(ctx)) return 1;
    ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    codes[1] = array_sum(ctx, 1.5, 2.25, &out) || out != 3.75 ||
               array_sum(ctx, -8, 2, &out) || out != -6 || clean(ctx, 2);
    observations = 0;
    lumen_v1_set_observer(ctx, observe);
    codes[2] = array_observed(ctx, -0.5, 9.25, &out) || out != 8.75 ||
               observations != 1 || clean(ctx, 3) || lumen_v1_metrics(ctx, &m) ||
               m.observations != 1 || m.polls != 6 || m.reads < 9 || m.writes != 9 ||
               m.peak_slab_bytes != LUMEN_SLAB_BYTES;

    /* Fail after the first store, then check that the next call works. */
    lumen_v1_set_observer(ctx, deny);
    out = -83.0;
    codes[3] = array_observed(ctx, 1, 2, &out) != 9 || out != -83.0 || clean(ctx, 4);
    lumen_v1_set_observer(ctx, 0);
    codes[4] = array_indexed(ctx, 12, 24, 1, &out) || out != 24 || clean(ctx, 5);
    out = -83.0;
    codes[5] = array_indexed(ctx, 1, 2, 2, &out) != EXCEPTION || out != -83.0 ||
               lumen_v1_take_error(ctx) != BOUNDS || clean(ctx, 6);
    codes[6] = array_indexed(ctx, 1, 2, -1, &out) != EXCEPTION || out != -83.0 ||
               lumen_v1_take_error(ctx) != BOUNDS || clean(ctx, 7);

    /* A live owner consumes the entire one-object budget. */
    Handle *held = 0;
    codes[7] = lumen_v1_array_new_f64(ctx, 2, &held) || !held ||
               lumen_v1_context_close(ctx) != LIVE ||
               array_sum(ctx, 1, 2, &out) != RESOURCE || out != -83.0 ||
               lumen_v1_take_error(ctx) != ALLOCATION;
    if (held) lumen_v1_release(ctx, held);
    codes[8] = clean(ctx, 8) || array_sum(ctx, 2, 3, &out) || out != 5 ||
               clean(ctx, 9) || lumen_v1_take_error(ctx);
    codes[9] = lumen_v1_context_close(ctx) != 0;
    ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 10;
    held = 0;
    codes[10] = lumen_v1_array_new_f64(ctx, 0, &held) || !held ||
               lumen_v1_array_get_f64(ctx, held, 0, &out) != EXCEPTION ||
               out != 5 || lumen_v1_take_error(ctx) != BOUNDS;
    if (held) lumen_v1_release(ctx, held);
    codes[11] = clean(ctx, 1) || lumen_v1_context_close(ctx);
    return 12;
}
