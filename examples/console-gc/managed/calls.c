/* Each result is checked against the hosted outcomes in calls.py.
   The receiver fixture separates construction, lookup and invocation. */
#include "context.h"
#include "reference.h"

#define RECEIVER ((11u << 21) | (1u << 16))

#ifdef LUMEN_TEST_CONTROLS
typedef Status (*Callback)(Context *, const Handle *, double, double, double *);
typedef struct LumenMethod { uint32_t shape, slot, signature; Callback entry; } Method;
extern Status lumen_v1_dispatch(Context *, const Handle *, const Method *, uint32_t,
                                uint32_t, uint32_t, double, double, double *);
extern Status lumen_v1_throw_ref(Context *, const Handle *);
extern Status lumen_v1_catch_ref(Context *, Handle **);
extern Status control_through(Context *, double, double, double *);
extern Status control_nested(Context *, double, double, double *);
extern Status control_cleanup(Context *, double, double, double *);
extern Status control_factory(Context *, double, double, Handle **);
extern Status control_guarded(Context *, double, double, double *);
extern double control_scalar(double, double);

static unsigned outcome(Entry fn, double x, double y, Status expected, double value,
                        unsigned created) {
    Context *ctx = lumen_v1_context_new(3, 1);
    if (!ctx) return 1;
    double out = -83, caught = -84;
    Metrics m;
    unsigned bad = fn(ctx, x, y, &out) != expected || live(ctx, 0, 0);
    if (expected == OK)
        bad |= out != value;
    else
        bad |= out != -83 || lumen_v1_catch_f64(ctx, &caught) || caught != value;
    bad |= lumen_v1_take_error(ctx) || lumen_v1_metrics(ctx, &m) ||
           m.allocations != created || m.releases != created;
    return bad | lumen_v1_context_close(ctx);
}

static unsigned escaped(void) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *f = 0;
    double out = -83;
    unsigned bad = control_factory(ctx, 3, 0, &f) || !f || live(ctx, 2, 1) ||
        lumen_v1_invoke(ctx, f, CALL_2, 2, 0, &out) != EXCEPTION || out != -83 ||
        lumen_v1_take_error(ctx) != SIGNATURE ||
        lumen_v1_invoke(ctx, f, CALL_1, 2, 0, &out) || out != 5 || live(ctx, 2, 1) ||
        lumen_v1_invoke(ctx, f, CALL_1, 4, 0, &out) || out != 9;
    lumen_v1_release(ctx, f);
    bad |= live(ctx, 0, 0);
    return bad | lumen_v1_context_close(ctx);
}

static unsigned refused(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *f = 0;
    unsigned bad = control_factory(ctx, 3, 0, &f) != RESOURCE || f ||
        lumen_v1_take_error(ctx) != ALLOCATION || live(ctx, 0, 0);
    return bad | lumen_v1_context_close(ctx);
}


static Status method(Context *ctx, const Handle *h, double x, double y, double *out) {
    double adjustment;
    Status s = lumen_v1_record_get_f64(ctx, h, RECEIVER, 0, &adjustment);
    if (s) return s;
    return control_through(ctx, x + adjustment, y, out);
}

static unsigned dispatch(void) {
    static const Method rows[] = {
        { RECEIVER + (1u << 21), 7, CALL_2, 0 }, { RECEIVER, 7, CALL_2, method }
    };
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    Metrics m;
    double out = -83;
    unsigned bad = lumen_v1_record_new(ctx, RECEIVER, &h) ||
        lumen_v1_record_set_f64(ctx, h, RECEIVER, 0, 5) ||
        lumen_v1_dispatch(ctx, h, rows, 2, 8, CALL_2, 2, 3, &out) != EXCEPTION ||
        lumen_v1_take_error(ctx) != METHOD || out != -83 ||
        lumen_v1_dispatch(ctx, h, rows, 2, 7, CALL_1, 2, 3, &out) != EXCEPTION ||
        lumen_v1_take_error(ctx) != SIGNATURE || out != -83 ||
        lumen_v1_dispatch(ctx, h, rows, 2, 7, CALL_2, 2, 3, &out) || out != 10 ||
        lumen_v1_metrics(ctx, &m) || m.allocations != 1 || live(ctx, 1, 1);
    lumen_v1_release(ctx, h);
    return bad | lumen_v1_context_close(ctx);
}

#endif

#ifdef LUMEN_TEST_BOUNDARIES
/* Neither unordered nor signed-zero input takes the negative branch.
   A full heap must reject exception construction before any catch runs. */
static unsigned error_boundary(Entry fn) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    union { double x; uint64_t bits; } value, zero, nan;
    zero.bits = UINT64_C(0x8000000000000000);
    nan.bits = UINT64_C(0x7ff8000000000011);
    Handle *hold = 0;
    unsigned bad = lumen_v1_record_new(ctx, RECEIVER, &hold) ||
        fn(ctx, zero.x, 11, &value.x) || value.bits != zero.bits ||
        fn(ctx, nan.x, 12, &value.x) || value.x == value.x;
    value.x = -83;
    bad |= fn(ctx, -1, 13, &value.x) != RESOURCE || value.x != -83 ||
           lumen_v1_take_error(ctx) != ALLOCATION || live(ctx, 1, 1);
    lumen_v1_release(ctx, hold);
    return bad | lumen_v1_context_close(ctx);
}

#endif

#ifdef LUMEN_TEST_CONTROLS
static unsigned thrown_owner(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *h = 0, *e = 0;
    unsigned bad = lumen_v1_record_new(ctx, RECEIVER, &h) ||
        lumen_v1_throw_ref(ctx, h) != EXCEPTION;
    lumen_v1_release(ctx, h);
    bad |= live(ctx, 1, 0) || lumen_v1_catch_ref(ctx, &e) || e != h ||
           lumen_v1_throw_ref(ctx, e) != EXCEPTION;
    lumen_v1_release(ctx, e);
    bad |= lumen_v1_take_error(ctx) != THROWN_OBJECT || live(ctx, 0, 0);
    return bad | lumen_v1_context_close(ctx);
}

#endif

/* DECLARATIONS */

unsigned lumen_test_cases(unsigned char *codes) {
    unsigned n = 0;
#ifdef LUMEN_TEST_CONTROLS
    codes[n++] = outcome(control_through, 4, 2, OK, 6, 0);
    codes[n++] = outcome(control_through, -3, 1, EXCEPTION, -3, 0);
    codes[n++] = outcome(control_nested, 4, 2, OK, 6, 0) | outcome(control_nested, -3, 1, OK, -2, 0);
    codes[n++] = outcome(control_cleanup, 4, 2, OK, 6, 1) | outcome(control_cleanup, -3, 1, EXCEPTION, -3, 1);
    codes[n++] = outcome(control_cleanup, 4, -8, EXCEPTION, -8, 1) | outcome(control_cleanup, -3, -8, EXCEPTION, -8, 1);
    codes[n++] = escaped();
    codes[n++] = refused();
    codes[n++] = outcome(control_guarded, 3, 2, OK, 5, 2) | outcome(control_guarded, 3, -4, OK, 7, 2);
    codes[n++] = dispatch();
    codes[n++] = thrown_owner();
    codes[n++] = control_scalar(4, 2) != 6 || control_scalar(-3, 1) != -2;
#endif
    /* LANGUAGE_CASES */
    return n;
}
