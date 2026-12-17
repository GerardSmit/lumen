static unsigned live(Context *ctx, unsigned count, unsigned owners) {
    Metrics m;
    return lumen_v1_poll(ctx) || lumen_v1_metrics(ctx, &m) || m.live != count || m.owners != owners;
}

typedef Status (*Entry)(Context *, double, double, double *);
typedef struct { double x, y, expected; } Vector;

static unsigned reference(Entry fn, const Vector *tests, unsigned count) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    unsigned bad = 0;
    for (unsigned i = 0; i < count; ++i) {
        double got = -83;
        bad |= fn(ctx, tests[i].x, tests[i].y, &got) != 0 ||
               got != tests[i].expected || live(ctx, 0, 0) || lumen_v1_take_error(ctx);
    }
    return bad | lumen_v1_context_close(ctx);
}
