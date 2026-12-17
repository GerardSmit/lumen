/* Private ABI fixture. Each test uses at most one slab, including on MD.
   The compiler supplies the actual imports and language entry points. */
#include "context.h"

/* Additional direct C calls check the ABI independently of the compiler. */
extern Status lumen_v1_array_index(Context *, const Handle *, uint32_t, uint32_t, uint32_t *);
extern Status lumen_v1_record_set_ref(Context *, Handle *, uint32_t, uint32_t, const Handle *);
extern Status lumen_v1_record_get_ref(Context *, const Handle *, uint32_t, uint32_t, Handle **);
extern Status lumen_v1_map_entry(Context *, const Handle *, uint32_t, uint32_t *, double *);
extern Status lumen_v1_string_equal(Context *, const Handle *, const Handle *, uint32_t *);
extern Status lumen_v1_string_concat(Context *, const Handle *, const Handle *, Handle **);
extern Status lumen_v1_string_unit(Context *, const Handle *, uint32_t, uint32_t, uint32_t *);

#include "reference.h"

#ifdef LUMEN_TEST_CONTROLS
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
    return bad | lumen_v1_context_close(ctx);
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
    return bad | lumen_v1_context_close(ctx);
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
    return bad | lumen_v1_context_close(ctx);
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
    return bad | lumen_v1_context_close(ctx);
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
    return bad | lumen_v1_context_close(ctx);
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
    return bad | lumen_v1_context_close(ctx);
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
    return bad | lumen_v1_context_close(ctx);
}

#endif

/* DECLARATIONS */

unsigned lumen_test_cases(unsigned char *codes) {
    unsigned n = 0;
#ifdef LUMEN_TEST_CONTROLS
    codes[n++] = cycle();
    codes[n++] = table();
    codes[n++] = number_keys();
    codes[n++] = prefix_sum();
    codes[n++] = units(UTF16, 4, 0xd83d, 0xde42);
    codes[n++] = units(CODE_POINTS, 3, 0x1f642, 0x1f642);
    codes[n++] = units(BYTES, 6, 0xf0, 0x82);
    codes[n++] = encoding();
    codes[n++] = indexing();
#endif
    /* LANGUAGE_CASES */
    return n;
}
