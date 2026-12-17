/* Test-only owner-thread host. Each control drives a counted frame through
   the public operations. No target timer or application scheduler is used. */
#include "context.h"
extern Status lumen_v1_poll(Context *);
#include "reference.h"

typedef Status (*Factory)(Context *, double, Handle **);
extern Status lumen_v1_frame_limit(Context *, uint32_t);
extern Status lumen_v1_job_limit(Context *, uint32_t);
extern Status lumen_v1_set_unhandled(Context *, void (*)(uint32_t));
extern Status lumen_v1_resume(Context *, const Handle *, uint32_t, double, double *);
extern Status lumen_v1_paused(Context *, const Handle *, uint32_t *, double *);
extern Status lumen_v1_task_result(Context *, const Handle *, double *);
extern Status lumen_v1_enqueue(Context *, const Handle *, uint32_t, double);
extern Status lumen_v1_poll_jobs(Context *, uint32_t, uint32_t *);
extern Status lumen_v1_delegate(Context *, const Handle *, const Handle *, uint32_t, double *);
extern Status lumen_v1_catch_f64(Context *, double *);
extern Status lumen_v1_throw_f64(Context *, double);

/* DECLARATIONS */

static unsigned finish(Context *ctx, Handle *h, unsigned bad) {
    lumen_v1_release(ctx, h);
    bad |= lumen_v1_take_error(ctx) || live(ctx, 0, 0);
    return bad | lumen_v1_context_close(ctx);
}

static unsigned suspended(Factory f, double expected) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    unsigned bad = f(ctx, 4, &h) || live(ctx, 2, 1) ||
        lumen_v1_resume(ctx, h, NEXT, 0, &v) != SUSPENDED || v != 4 || live(ctx, 2, 1) ||
        lumen_v1_resume(ctx, h, NEXT, 2, &v) || v != expected || live(ctx, 1, 1) ||
        lumen_v1_resume(ctx, h, NEXT, 5, &v) != INVALID || v != expected;
    return finish(ctx, h, bad);
}

static unsigned check_finally(Factory f, unsigned op, unsigned raised) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    unsigned bad = f(ctx, 4, &h) || live(ctx, 2, 1)
        || lumen_v1_resume(ctx, h, NEXT, 0, &v) != SUSPENDED || v != 4;
    Status s = lumen_v1_resume(ctx, h, op, 42, &v);
    if (raised) bad |= s != EXCEPTION || v != 4 || lumen_v1_catch_f64(ctx, &v) || v != 5;
    else bad |= s != OK || v != 5;
    return finish(ctx, h, bad | live(ctx, 1, 1));
}

static unsigned cleanup_paths(Factory f, unsigned raised) {
    return check_finally(f, NEXT, raised) | check_finally(f, THROW, raised) | check_finally(f, CLOSE, raised);
}
static unsigned test_cleanup(Factory f) { return cleanup_paths(f, 0); }
static unsigned test_override(Factory f) { return cleanup_paths(f, 1); }

static unsigned test_stream(Factory f) { return suspended(f, 6); }
static unsigned test_await(Factory f) { return suspended(f, 3); }

/* Three native steps, two saved caller inputs and one sent value.
   The host only owns the exported frame. Test every partial constructor
   failure, then send, throw, explicitly close and drop while suspended. */
static unsigned chain(Factory f, unsigned budget, unsigned op) {
    Context *ctx = lumen_v1_context_new(budget, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    uint32_t reason = 0;
    double v = -83;
    unsigned bad = f(ctx, 4, &h) || live(ctx, 2, 1);
    Status s = lumen_v1_resume(ctx, h, NEXT, 0, &v);
    if (budget < 6) {
        bad |= s != RESOURCE || v != -83 || lumen_v1_take_error(ctx) != ALLOCATION || live(ctx, 1, 1);
    } else {
        bad |= s != SUSPENDED || v != 4 || live(ctx, 6, 1) ||
            lumen_v1_paused(ctx, h, &reason, &v) || reason != YIELDED || v != 4;
        if (op != 99) {
            s = lumen_v1_resume(ctx, h, op, 2, &v);
            if (op == THROW) {
                bad |= s != EXCEPTION || v != 4 || lumen_v1_catch_f64(ctx, &v) || v != 2;
            } else {
                bad |= s != OK || v != (op == CLOSE ? 2 : 14);
            }
            bad |= live(ctx, 1, 1);
        }
    }
    return finish(ctx, h, bad);
}

static unsigned test_nested(Factory f) {
    unsigned result = 0;
    for (unsigned budget = 2; budget < 6; ++budget) result |= chain(f, budget, NEXT);
    return result | chain(f, 6, NEXT) | chain(f, 6, THROW) | chain(f, 6, CLOSE) | chain(f, 6, 99);
}

/* Delegate to a generated leaf. Drop both external references to the bank
   and child immediately. Only the parent's edges keep them alive at poll. */
#define BANK ((19u << 21) | (1u << 16))
static Factory leaf;
static unsigned closed, refused;
static Status parent(Context *ctx, const Handle *h, const Handle *bank,
                     uint32_t pc, uint32_t op, double sent, double *out) {
    (void)bank;
    if (op == CLOSE) { ++closed; *out = sent; return OK; }
    if (!pc) {
        Handle *child = 0;
        double v = -83;
        if (lumen_v1_resume(ctx, h, NEXT, 0, &v) == INVALID && v == -83) ++refused;
        Status s = leaf(ctx, 4, &child);
        if (!s) s = lumen_v1_delegate(ctx, h, child, 1, out);
        lumen_v1_release(ctx, child);
        return s;
    }
    if (pc != 1) return INVALID;
    if (op == THROW) return lumen_v1_throw_f64(ctx, sent);
    *out = sent + 1;
    return OK;
}

static unsigned nested(Factory f, unsigned drop, unsigned reenter) {
    Context *ctx = lumen_v1_context_new(4, 1);
    if (!ctx) return 1;
    Handle *bank = 0, *outer = 0;
    double v = -83;
    leaf = f; closed = 0; refused = 0;
    unsigned bad = lumen_v1_frame_bank(ctx, BANK, &bank) ||
        lumen_v1_frame_new(ctx, bank, COROUTINE, parent, &outer);
    lumen_v1_release(ctx, bank);
    bad |= lumen_v1_resume(ctx, outer, NEXT, 0, &v) != SUSPENDED || v != 4 || live(ctx, 4, 1);
    uint32_t reason = 0;
    bad |= lumen_v1_paused(ctx, outer, &reason, &v) || reason != YIELDED || v != 4;
    Metrics m;
    bad |= lumen_v1_metrics(ctx, &m) || m.peak_slab_bytes == 0;
    if (reenter) bad |= refused != 1;
    if (!drop) {
        bad |= lumen_v1_resume(ctx, outer, NEXT, 2, &v) || v != 7 || live(ctx, 1, 1);
    }
    bad = finish(ctx, outer, bad);
    return bad | (closed != drop);
}

static unsigned test_yield(Factory f) { return nested(f, 0, 1); }

static unsigned task_result(Factory f, double sent, double expected) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    uint32_t reason = 0;
    double token = -1;
    unsigned bad = f(ctx, 4, &h) || lumen_v1_paused(ctx, h, &reason, &token) || reason != WAITING ||
        token != 4 || lumen_v1_task_result(ctx, h, &v) != SUSPENDED ||
        v != -83 || live(ctx, 2, 1) || lumen_v1_resume(ctx, h, NEXT, sent, &v) || v != expected ||
        lumen_v1_task_result(ctx, h, &v) || v != expected || live(ctx, 1, 1) ||
        lumen_v1_paused(ctx, h, &reason, &token) != INVALID || token != 4;
    return finish(ctx, h, bad);
}

static unsigned test_signal(Factory f) {
    return task_result(f, 2, 3) || task_result(f, -1, 0) || task_result(f, 0, 1);
}

static unsigned resolved(Factory f, unsigned steps, double expected, unsigned reject) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    uint32_t ran = 99;
    unsigned bad = lumen_v1_job_limit(ctx, 1) || f(ctx, 4, &h);
    for (unsigned i = 0; i < steps; ++i) {
        bad |= lumen_v1_task_result(ctx, h, &v) != SUSPENDED || v != -83 || live(ctx, 2, 1) ||
               lumen_v1_poll_jobs(ctx, 1, &ran) != (i + 1 < steps ? SUSPENDED : OK) || ran != 1;
    }
    if (reject) {
        for (unsigned i = 0; i < 2; ++i) {
            v = -83;
            bad |= lumen_v1_task_result(ctx, h, &v) != EXCEPTION || v != -83 ||
                   lumen_v1_catch_f64(ctx, &v) || v != expected;
        }
    } else {
        bad |= lumen_v1_task_result(ctx, h, &v) || v != expected;
    }
    bad |= lumen_v1_poll_jobs(ctx, 1, &ran) || ran || live(ctx, 1, 1);
    return finish(ctx, h, bad);
}
static unsigned test_later(Factory f) { return resolved(f, 1, 8, 0); }
static unsigned test_immediate(Factory f) { return resolved(f, 0, 8, 0); }
static unsigned test_reject(Factory f) { return resolved(f, 1, 8, 1); }
static unsigned test_twice(Factory f) { return resolved(f, 2, 12, 0); }

static unsigned wake(Factory f, unsigned op) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    uint32_t ran = 99;
    unsigned bad = lumen_v1_job_limit(ctx, 1) || f(ctx, 4, &h) ||
        lumen_v1_poll_jobs(ctx, 1, &ran) || ran || lumen_v1_resume(ctx, h, NEXT, 2, &v) != INVALID ||
        lumen_v1_enqueue(ctx, h, op, 2) || lumen_v1_enqueue(ctx, h, NEXT, 7) != INVALID ||
        lumen_v1_task_result(ctx, h, &v) != SUSPENDED || v != -83 || live(ctx, 2, 1) ||
        lumen_v1_poll_jobs(ctx, 0, &ran) != SUSPENDED || ran ||
        lumen_v1_poll_jobs(ctx, 1, &ran) || ran != 1;
    if (op == THROW) {
        bad |= lumen_v1_task_result(ctx, h, &v) != EXCEPTION || lumen_v1_catch_f64(ctx, &v) || v != 2;
    } else {
        bad |= lumen_v1_task_result(ctx, h, &v) || v != 3;
    }
    return finish(ctx, h, bad);
}
static unsigned test_checkpoint(Factory f) { return wake(f, NEXT); }

#ifdef LUMEN_TEST_CONTROLS
static unsigned cancel(void) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    uint32_t ran = 99;
    double v = -83;
    unsigned bad = lumen_v1_job_limit(ctx, 1) || pause_javascript_later(ctx, 4, &h) ||
        lumen_v1_resume(ctx, h, CLOSE, 7, &v) || v != 7 || live(ctx, 1, 1) ||
        lumen_v1_poll_jobs(ctx, 1, &ran) || ran;
    return finish(ctx, h, bad);
}

static unsigned throwing(void) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    unsigned bad = pause_python_stream(ctx, 4, &h) || lumen_v1_resume(ctx, h, NEXT, 0, &v) != SUSPENDED ||
        lumen_v1_resume(ctx, h, THROW, 6, &v) != EXCEPTION || v != 4 ||
        lumen_v1_catch_f64(ctx, &v) || v != 6 || live(ctx, 1, 1);
    return finish(ctx, h, bad);
}

static uint32_t reason;
static void unhandled(uint32_t code) { reason = code; }

static unsigned abandon(unsigned early) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    uint32_t ran = 99;
    reason = 0;
    unsigned bad = lumen_v1_job_limit(ctx, 1) || lumen_v1_set_unhandled(ctx, unhandled) ||
        pause_javascript_reject(ctx, 4, &h);
    if (early) { lumen_v1_release(ctx, h); h = 0; }
    bad |= live(ctx, 2, early ? 0 : 1) || reason || lumen_v1_poll_jobs(ctx, 1, &ran) || ran != 1;
    bad = finish(ctx, h, bad);
    return bad | (reason != THROWN_NUMBER);
}

static unsigned fifo(void) {
    Context *ctx = lumen_v1_context_new(4, 1);
    if (!ctx) return 1;
    Handle *a = 0, *b = 0;
    double v = -83;
    uint32_t ran = 99;
    unsigned bad = lumen_v1_job_limit(ctx, 2) || pause_javascript_twice(ctx, 4, &a) ||
        pause_typescript_later(ctx, 5, &b) || lumen_v1_poll_jobs(ctx, 2, &ran) != SUSPENDED || ran != 2 ||
        lumen_v1_task_result(ctx, a, &v) != SUSPENDED || lumen_v1_task_result(ctx, b, &v) || v != 10 ||
        lumen_v1_poll_jobs(ctx, 1, &ran) || ran != 1 || lumen_v1_task_result(ctx, a, &v) || v != 12;
    lumen_v1_release(ctx, b);
    return finish(ctx, a, bad);
}

static unsigned limit(unsigned frames) {
    Context *ctx = lumen_v1_context_new(frames == 2 ? 1 : 2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    unsigned bad = lumen_v1_frame_limit(ctx, frames == 1 ? 0 : 1) ||
        pause_javascript_later(ctx, 4, &h) != RESOURCE || h ||
        lumen_v1_take_error(ctx) != (frames == 2 ? ALLOCATION : frames ? FRAME_LIMIT : JOB_LIMIT);
    return finish(ctx, h, bad);
}

#endif

unsigned lumen_test_cases(unsigned char *codes) {
    unsigned n = 0;
#ifdef LUMEN_TEST_CONTROLS
    codes[n++] = nested(pause_javascript_stream, 0, 0);
    codes[n++] = nested(pause_python_stream, 1, 0);
    codes[n++] = cancel();
    codes[n++] = throwing();
    codes[n++] = abandon(0);
    codes[n++] = fifo();
    codes[n++] = limit(1) || limit(2);
    codes[n++] = limit(0);
    codes[n++] = wake(pause_javascript_checkpoint, THROW);
    codes[n++] = abandon(1);
    codes[n++] = nested(pause_luau_yield, 0, 1);
#endif
    /* LANGUAGE_CASES */
    return n;
}
