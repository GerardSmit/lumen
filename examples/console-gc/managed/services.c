/* C callers of the managed runtime services in services.h: bounded storage, calls through counted
   closures, exceptions, frames that suspend and the job queue. No compiler takes part, so every
   console runs the same checks. Each test uses at most one slab, including on MD. */
#include <stdint.h>
typedef struct LumenContext Context;
typedef struct LumenHandle Handle;
typedef uint32_t Status;
typedef struct {
    uint32_t allocations, reads, writes, releases, polls, observations;
    uint32_t peak_slab_bytes, live, owners;
} Metrics;

/* SERVICES */

extern Context *lumen_v1_context_new(uint32_t, uint32_t);
extern Status lumen_v1_context_close(Context *);
extern void lumen_console_give_back(void);
extern uint32_t lumen_v1_take_error(Context *);
extern Status lumen_v1_metrics(const Context *, Metrics *);
extern Status lumen_v1_frame_limit(Context *, uint32_t);
extern Status lumen_v1_job_limit(Context *, uint32_t);
extern Status lumen_v1_set_unhandled(Context *, void (*)(uint32_t));

/* The arena of the consoles is one piece again only when it got every block back. */
static Status close_context(Context *ctx) {
    Status closed = lumen_v1_context_close(ctx);
    lumen_console_give_back();
    return closed;
}

static unsigned live(Context *ctx, unsigned count, unsigned owners) {
    Metrics m;
    return lumen_v1_poll(ctx) || lumen_v1_metrics(ctx, &m) || m.live != count || m.owners != owners;
}

static unsigned cycle(void) {
    /* Type 1 has one numeric field followed by a counted reference. */
    const uint32_t shape = (1u << 21) | (2u << 16) | 2;
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *a = 0, *b = 0, *child = 0;
    double v = -7;
    unsigned bad =
        lumen_v1_record_new(ctx, shape, &a) || lumen_v1_record_new(ctx, shape, &b) ||
        lumen_v1_record_set_ref(ctx, a, shape, 1, a) || live(ctx, 2, 2) ||
        lumen_v1_record_set_ref(ctx, a, shape, 1, b) ||
        lumen_v1_record_set_ref(ctx, a, shape, 1, b) || live(ctx, 2, 2) ||
        lumen_v1_record_set_ref(ctx, b, shape, 1, a) ||
        lumen_v1_record_set_f64(ctx, b, shape, 0, 37.5) ||
        lumen_v1_record_set_f64(ctx, b, shape, 1, 0) != EXCEPTION || lumen_v1_take_error(ctx) != TYPE ||
        lumen_v1_record_set_f64(ctx, b, shape ^ 1, 0, 0) != EXCEPTION || lumen_v1_take_error(ctx) != TYPE;
    lumen_v1_release(ctx, b);
    bad |= live(ctx, 2, 1) || lumen_v1_record_get_ref(ctx, a, shape, 1, &child) || !child;
    lumen_v1_release(ctx, a);
    bad |= live(ctx, 2, 1) || lumen_v1_record_get_f64(ctx, child, shape, 0, &v) || v != 37.5;
    lumen_v1_release(ctx, child);
    bad |= live(ctx, 0, 0);
    return bad | close_context(ctx);
}

static unsigned table(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = 7;
    uint32_t k = 0;
    unsigned bad = lumen_v1_map_new(ctx, 2, &h) ||
        lumen_v1_map_get(ctx, h, 22, &v) != EXCEPTION || lumen_v1_take_error(ctx) != MISSING || v != 7 ||
        lumen_v1_map_set(ctx, h, 22, 7) || lumen_v1_map_set(ctx, h, 3, 5) ||
        lumen_v1_map_set(ctx, h, 22, 9) || live(ctx, 1, 1) ||
        lumen_v1_map_set(ctx, h, 0, 5) != RESOURCE || lumen_v1_take_error(ctx) != ALLOCATION ||
        lumen_v1_map_entry(ctx, h, 0, &k, &v) || v != 9 || k != 22 ||
        lumen_v1_map_entry(ctx, h, 1, &k, &v) || v != 5 || k != 3 ||
        lumen_v1_map_entry(ctx, h, 2, &k, &v) != EXCEPTION ||
        lumen_v1_take_error(ctx) != BOUNDS || v != 5 || k != 3;
    lumen_v1_release(ctx, h);
    bad |= live(ctx, 0, 0);
    return bad | close_context(ctx);
}

/* Exercise exact bits independently of the frontend and soft-float
   conventions. Neither the zero sign nor the NaN payload creates a key. */
static unsigned number_keys(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    union { uint64_t bits; double key; } a = { UINT64_C(0x7ff8000000000034) };
    union { uint64_t bits; double key; } b = { UINT64_C(0xfff8000000000078) };
    double v = -7;
    uint32_t n = 9;
    unsigned bad = lumen_v1_number_map_new(ctx, 2, &h) ||
        lumen_v1_number_map_get(ctx, h, 5, &v) != EXCEPTION || lumen_v1_take_error(ctx) != MISSING || v != -7 ||
        lumen_v1_number_map_has(ctx, h, 5, &n) || n ||
        lumen_v1_number_map_set(ctx, h, -0.0, 7) ||
        lumen_v1_number_map_set(ctx, h, a.key, 3) || live(ctx, 1, 1) ||
        lumen_v1_number_map_set(ctx, h, b.key, 11) ||
        lumen_v1_number_map_has(ctx, h, 0.0, &n) || n != 1 ||
        lumen_v1_number_map_get(ctx, h, 0.0, &v) || v != 7 ||
        lumen_v1_number_map_get(ctx, h, a.key, &v) || v != 11 ||
        lumen_v1_number_map_set(ctx, h, 42, 0) != RESOURCE || lumen_v1_take_error(ctx) != ALLOCATION ||
        lumen_v1_number_map_len(ctx, h, &n) || n != 2 ||
        lumen_v1_map_get(ctx, h, 0, &v) != EXCEPTION || lumen_v1_take_error(ctx) != TYPE || v != 11;
    lumen_v1_release(ctx, h);
    bad |= live(ctx, 0, 0);
    return bad | close_context(ctx);
}

static unsigned prefix_sum(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double sum = 42;
    unsigned bad = lumen_v1_array_new_f64(ctx, 4, &h) ||
        lumen_v1_array_sum_f64(ctx, h, 0, &sum) || sum != 0 ||
        lumen_v1_array_set_f64(ctx, h, 0, 1.0e20) ||
        lumen_v1_array_set_f64(ctx, h, 1, 1) ||
        lumen_v1_array_set_f64(ctx, h, 2, -1.0e20) ||
        lumen_v1_array_set_f64(ctx, h, 3, 7) || live(ctx, 1, 1) ||
        lumen_v1_array_sum_f64(ctx, h, 3, &sum) || sum != 0 ||
        lumen_v1_array_sum_f64(ctx, h, 4, &sum) || sum != 7 ||
        lumen_v1_array_sum_f64(ctx, h, 5, &sum) != EXCEPTION || lumen_v1_take_error(ctx) != BOUNDS || sum != 7;
    lumen_v1_release(ctx, h);
    bad |= live(ctx, 0, 0);
    return bad | close_context(ctx);
}

static unsigned units(uint32_t mode, uint32_t len, uint32_t first, uint32_t last) {
    static const uint8_t input[] = { 'A', 0, 0xf0, 0x9f, 0x99, 0x82 };
    Context *ctx = lumen_v1_context_new(3, 1);
    if (!ctx) return 1;
    Handle *h = 0, *empty = 0, *copy = 0, *refused = 0;
    uint32_t v = 7;
    unsigned bad =
        lumen_v1_string_new(ctx, mode, input, sizeof input, &h) ||
        lumen_v1_string_new(ctx, mode, 0, 0, &empty) ||
        lumen_v1_string_concat(ctx, empty, h, &copy) || live(ctx, 3, 3) ||
        lumen_v1_string_concat(ctx, copy, h, &refused) != RESOURCE || refused ||
        lumen_v1_take_error(ctx) != ALLOCATION ||
        lumen_v1_string_equal(ctx, empty, h, &v) || v ||
        lumen_v1_string_equal(ctx, copy, h, &v) || v != 1 ||
        lumen_v1_string_len(ctx, empty, &v) || v ||
        lumen_v1_string_len(ctx, h, &v) || v != len ||
        lumen_v1_string_unit(ctx, h, ZERO_BASED, 1, &v) || v ||
        lumen_v1_string_unit(ctx, h, ONE_BASED, 3, &v) || v != first ||
        lumen_v1_string_unit(ctx, h, FROM_END, ~0u, &v) || v != last ||
        lumen_v1_string_unit(ctx, h, ZERO_BASED, len, &v) != EXCEPTION ||
        lumen_v1_take_error(ctx) != BOUNDS || v != last;
    lumen_v1_release(ctx, copy);
    lumen_v1_release(ctx, empty);
    lumen_v1_release(ctx, h);
    bad |= live(ctx, 0, 0);
    return bad | close_context(ctx);
}

static unsigned encoding(void) {
    static const uint8_t malformed[] = { 0xc0, 0x80 };
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    unsigned bad = lumen_v1_string_new(ctx, UTF16, malformed, 2, &h) != EXCEPTION ||
        h || lumen_v1_take_error(ctx) != ENCODING || live(ctx, 0, 0) ||
        lumen_v1_string_new(ctx, BYTES, malformed, 2, &h);
    lumen_v1_release(ctx, h);
    return bad | close_context(ctx);
}

static unsigned indexing(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    uint32_t pos = 7;
    Handle *h = 0;
    unsigned bad = lumen_v1_array_new_f64(ctx, 3, &h) ||
        lumen_v1_array_index(ctx, h, ZERO_BASED, 0, &pos) || pos ||
        lumen_v1_array_index(ctx, h, ONE_BASED, 3, &pos) || pos != 2 ||
        lumen_v1_array_index(ctx, h, FROM_END, ~1u, &pos) || pos != 1 ||
        lumen_v1_array_index(ctx, h, ONE_BASED, 0, &pos) != EXCEPTION || pos != 1 ||
        lumen_v1_take_error(ctx) != BOUNDS ||
        lumen_v1_array_index(ctx, h, FROM_END, 0x80000000u, &pos) != EXCEPTION ||
        lumen_v1_take_error(ctx) != BOUNDS || pos != 1;
    lumen_v1_release(ctx, h);
    return bad | close_context(ctx);
}

#define CELL ((12u << 21) | (1u << 16))
#define RECEIVER ((11u << 21) | (1u << 16))

/* x += n through a closure that owns x. A negative n throws x. */
static Status add_to_cell(Context *ctx, const Handle *cell, double n, double unused, double *out) {
    double x = 0;
    (void)unused;
    Status s = lumen_v1_record_get_f64(ctx, cell, CELL, 0, &x);
    if (s) return s;
    if (n < 0) return lumen_v1_throw_f64(ctx, x);
    s = lumen_v1_record_set_f64(ctx, (Handle *)cell, CELL, 0, x + n);
    if (!s) *out = x + n;
    return s;
}

static Status counter(Context *ctx, double x, Handle **out) {
    Handle *cell = 0;
    Status s = lumen_v1_record_new(ctx, CELL, &cell);
    if (s) return s;
    s = lumen_v1_record_set_f64(ctx, cell, CELL, 0, x);
    if (!s) s = lumen_v1_bind(ctx, cell, CALL_1, add_to_cell, out);
    lumen_v1_release(ctx, cell);
    return s;
}

static unsigned escaped(void) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *f = 0;
    double out = -83;
    unsigned bad = counter(ctx, 3, &f) || !f || live(ctx, 2, 1) ||
        lumen_v1_invoke(ctx, f, CALL_2, 2, 0, &out) != EXCEPTION || out != -83 ||
        lumen_v1_take_error(ctx) != SIGNATURE ||
        lumen_v1_invoke(ctx, f, CALL_1, 2, 0, &out) || out != 5 || live(ctx, 2, 1) ||
        lumen_v1_invoke(ctx, f, CALL_1, 4, 0, &out) || out != 9;
    lumen_v1_release(ctx, f);
    bad |= live(ctx, 0, 0);
    return bad | close_context(ctx);
}

static unsigned refused(void) {
    Context *ctx = lumen_v1_context_new(1, 1);
    if (!ctx) return 1;
    Handle *f = 0;
    unsigned bad = counter(ctx, 3, &f) != RESOURCE || f ||
        lumen_v1_take_error(ctx) != ALLOCATION || live(ctx, 0, 0);
    return bad | close_context(ctx);
}

static Status method(Context *ctx, const Handle *h, double x, double y, double *out) {
    double adjustment;
    Status s = lumen_v1_record_get_f64(ctx, h, RECEIVER, 0, &adjustment);
    if (s) return s;
    *out = x + adjustment + y;
    return OK;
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
    return bad | close_context(ctx);
}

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
    return bad | close_context(ctx);
}

#define FRAME ((13u << 21) | (2u << 16))
typedef Status (*Factory)(Context *, double, Handle **);
typedef Status (*Step)(Context *, const Handle *, const Handle *, uint32_t, uint32_t, double, double *);

/* A frame owns the bank that keeps x between its steps. */
static Status start(Context *ctx, double x, uint32_t kind, Step step, Handle **out) {
    Handle *bank = 0;
    Status s = lumen_v1_frame_bank(ctx, FRAME, &bank);
    if (s) return s;
    s = lumen_v1_record_set_f64(ctx, bank, FRAME, 0, x);
    if (!s) s = lumen_v1_frame_new(ctx, bank, kind, step, out);
    lumen_v1_release(ctx, bank);
    return s;
}

/* Yields x and returns x + the value sent. */
static Status stream_step(Context *ctx, const Handle *h, const Handle *bank, uint32_t pc, uint32_t op,
                          double sent, double *out) {
    double x = 0;
    if (op == THROW) return lumen_v1_throw_f64(ctx, sent);
    if (op == CLOSE) { *out = sent; return OK; }
    Status s = lumen_v1_record_get_f64(ctx, bank, FRAME, 0, &x);
    if (s) return s;
    if (!pc) return lumen_v1_suspend(ctx, h, YIELDED, 1, x);
    *out = x + sent;
    return OK;
}
static Status stream(Context *ctx, double x, Handle **out) { return start(ctx, x, GENERATOR, stream_step, out); }
static Status yielding(Context *ctx, double x, Handle **out) { return start(ctx, x, COROUTINE, stream_step, out); }

/* Await x, `turns` times, then return or throw the sum of x and every value received. */
static Status await_step(Context *ctx, const Handle *h, const Handle *bank, uint32_t pc, uint32_t op,
                         double sent, double *out, uint32_t turns, unsigned reject) {
    double sum = 0;
    if (op == THROW) return lumen_v1_throw_f64(ctx, sent);
    if (op == CLOSE) { *out = sent; return OK; }
    Status s = lumen_v1_record_get_f64(ctx, bank, FRAME, 0, &sum);
    if (s) return s;
    if (!pc) return lumen_v1_suspend(ctx, h, READY_JOB, 1, sum);
    sum += sent;
    if (pc < turns) {
        s = lumen_v1_record_set_f64(ctx, (Handle *)bank, FRAME, 0, sum);
        return s ? s : lumen_v1_suspend(ctx, h, READY_JOB, pc + 1, sent);
    }
    if (reject) return lumen_v1_throw_f64(ctx, sum);
    *out = sum;
    return OK;
}
#define AWAITING(name, turns, reject) \
    static Status name##_step(Context *ctx, const Handle *h, const Handle *bank, uint32_t pc, uint32_t op, \
                              double sent, double *out) { \
        return await_step(ctx, h, bank, pc, op, sent, out, turns, reject); \
    } \
    static Status name(Context *ctx, double x, Handle **out) { return start(ctx, x, PROMISE, name##_step, out); }
AWAITING(later, 1, 0)
AWAITING(twice, 2, 0)
AWAITING(rejected, 1, 1)

/* Waits for the host, then returns the value it sends + 1. */
static Status checkpoint_step(Context *ctx, const Handle *h, const Handle *bank, uint32_t pc, uint32_t op,
                              double sent, double *out) {
    (void)bank;
    if (op == THROW) return lumen_v1_throw_f64(ctx, sent);
    if (op == CLOSE) { *out = sent; return OK; }
    if (!pc) return lumen_v1_suspend(ctx, h, WAITING, 1, 4);
    *out = sent + 1;
    return OK;
}
static Status checkpoint(Context *ctx, double x, Handle **out) { return start(ctx, x, PROMISE, checkpoint_step, out); }

static unsigned finish(Context *ctx, Handle *h, unsigned bad) {
    lumen_v1_release(ctx, h);
    bad |= lumen_v1_take_error(ctx) || live(ctx, 0, 0);
    return bad | close_context(ctx);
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

/* Delegate to a leaf. Drop both external references to the bank
   and child immediately. Only the parent's edges keep them alive at poll. */
#define BANK ((19u << 21) | (1u << 16))
static Factory leaf;
static unsigned closed, reentered;
static Status parent(Context *ctx, const Handle *h, const Handle *bank,
                     uint32_t pc, uint32_t op, double sent, double *out) {
    (void)bank;
    if (op == CLOSE) { ++closed; *out = sent; return OK; }
    if (!pc) {
        Handle *child = 0;
        double v = -83;
        if (lumen_v1_resume(ctx, h, NEXT, 0, &v) == INVALID && v == -83) ++reentered;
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
    leaf = f; closed = 0; reentered = 0;
    unsigned bad = lumen_v1_frame_bank(ctx, BANK, &bank) ||
        lumen_v1_frame_new(ctx, bank, COROUTINE, parent, &outer);
    lumen_v1_release(ctx, bank);
    bad |= lumen_v1_resume(ctx, outer, NEXT, 0, &v) != SUSPENDED || v != 4 || live(ctx, 4, 1);
    uint32_t reason = 0;
    bad |= lumen_v1_paused(ctx, outer, &reason, &v) || reason != YIELDED || v != 4;
    Metrics m;
    bad |= lumen_v1_metrics(ctx, &m) || m.peak_slab_bytes == 0;
    if (reenter) bad |= reentered != 1;
    if (!drop) {
        bad |= lumen_v1_resume(ctx, outer, NEXT, 2, &v) || v != 7 || live(ctx, 1, 1);
    }
    bad = finish(ctx, outer, bad);
    return bad | (closed != drop);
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

static unsigned cancel(void) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    uint32_t ran = 99;
    double v = -83;
    unsigned bad = lumen_v1_job_limit(ctx, 1) || later(ctx, 4, &h) ||
        lumen_v1_resume(ctx, h, CLOSE, 7, &v) || v != 7 || live(ctx, 1, 1) ||
        lumen_v1_poll_jobs(ctx, 1, &ran) || ran;
    return finish(ctx, h, bad);
}

static unsigned throwing(void) {
    Context *ctx = lumen_v1_context_new(2, 1);
    if (!ctx) return 1;
    Handle *h = 0;
    double v = -83;
    unsigned bad = stream(ctx, 4, &h) || lumen_v1_resume(ctx, h, NEXT, 0, &v) != SUSPENDED ||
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
        rejected(ctx, 4, &h);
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
    unsigned bad = lumen_v1_job_limit(ctx, 2) || twice(ctx, 4, &a) ||
        later(ctx, 5, &b) || lumen_v1_poll_jobs(ctx, 2, &ran) != SUSPENDED || ran != 2 ||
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
        later(ctx, 4, &h) != RESOURCE || h ||
        lumen_v1_take_error(ctx) != (frames == 2 ? ALLOCATION : frames ? FRAME_LIMIT : JOB_LIMIT);
    return finish(ctx, h, bad);
}

unsigned lumen_test_cases(unsigned char *codes) {
    unsigned n = 0;
    codes[n++] = cycle();
    codes[n++] = table();
    codes[n++] = number_keys();
    codes[n++] = prefix_sum();
    codes[n++] = units(UTF16, 4, 0xd83d, 0xde42);
    codes[n++] = units(CODE_POINTS, 3, 0x1f642, 0x1f642);
    codes[n++] = units(BYTES, 6, 0xf0, 0x82);
    codes[n++] = encoding();
    codes[n++] = indexing();
    codes[n++] = escaped();
    codes[n++] = refused();
    codes[n++] = dispatch();
    codes[n++] = thrown_owner();
    codes[n++] = suspended(stream, 6);
    codes[n++] = nested(stream, 0, 0);
    codes[n++] = nested(stream, 1, 0);
    codes[n++] = nested(yielding, 0, 1);
    codes[n++] = resolved(later, 1, 8, 0) || resolved(twice, 2, 12, 0);
    codes[n++] = resolved(rejected, 1, 8, 1);
    codes[n++] = cancel();
    codes[n++] = throwing();
    codes[n++] = abandon(0);
    codes[n++] = abandon(1);
    codes[n++] = fifo();
    codes[n++] = limit(1) || limit(2);
    codes[n++] = limit(0);
    codes[n++] = wake(checkpoint, NEXT);
    codes[n++] = wake(checkpoint, THROW);
    return n;
}
