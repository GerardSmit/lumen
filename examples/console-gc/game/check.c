/* A game loop that owns one compiled script per actor. Each frame crosses the C ABI into the
   script and back. game.py lists the scripts in SCRIPTS and builds this for a console or, with
   LUMEN_HOSTED, for this machine. */
#include "dynamic.h"
#ifdef LUMEN_HOSTED
#include "hosted.h"
#define GAME_LIVE 262144u
#define GAME_CHUNKS 256u
#else
extern void lumen_arena_extend(void *start, size_t bytes);
#define GAME_LIVE 16384u
#define GAME_CHUNKS 64u
#endif

typedef struct {
    Status (*open)(Context *);
    Status (*main)(Context *);
    Status (*place)(Context *, double position, double speed, double *out);
    Status (*step)(Context *, double dt, double *out);
    Status (*say)(Context *, double n, double *out);
    Status (*fail)(Context *, double n, double *out);
} Script;

/* DECLARATIONS */

static const Script scripts[] = {
    /* SCRIPTS */
};

static uint32_t stack_bytes;
static uint32_t live_limit = GAME_LIVE;
static char heard[16];
static uint32_t heard_length;

static void listen(uint32_t channel, const uint8_t *bytes, uint32_t length) {
    if (channel != 0) return;
    for (uint32_t i = 0; i < length; ++i)
        if (heard_length < sizeof heard) heard[heard_length++] = (char)bytes[i];
}

static int same(const char *text, const char *expected) {
    while (*expected)
        if (*text++ != *expected++) return 0;
    return 1;
}

static Context *load(const Script *script) {
    Context *ctx = lumen_v1_context_new(live_limit, GAME_CHUNKS);
    if (!ctx) return 0;
    lumen_v1_set_output(ctx, listen);
    lumen_v1_set_stack(ctx, stack_bytes);
#ifdef LUMEN_HOSTED
    lumen_v1_set_clock(ctx, host_clock);
#endif
    if (script->open(ctx) == LUMEN_OK && script->main(ctx) == LUMEN_OK) return ctx;
    lumen_v1_take_error(ctx);
    lumen_v1_context_close(ctx);
    return 0;
}

/* The motion of the scripts in C. Every value is a multiple of 1/8, so the results are exact. */
typedef struct { double x, speed; } Model;
static double advance(Model *m, double dt) {
    m->x += m->speed * dt;
    if (m->x > 8 || m->x < 0) {
        m->x = m->x < 0 ? 0 : 8;
        m->speed = -m->speed;
    }
    return m->x;
}

static int frames(const Script *script, Context *ctx, Model *m, unsigned count, double dt) {
    for (unsigned i = 0; i < count; ++i) {
        double x = -1;
        if (script->step(ctx, dt, &x) != LUMEN_OK || x != advance(m, dt)) return 0;
    }
    return 1;
}

/* 0, or the number of the first check that failed. */
static unsigned play(const Script *script) {
    Context *first = load(script), *second = 0;
    if (!first) {
        lumen_console_give_back();
        return 1;
    }
    unsigned result = 2;
    double started = 0, out = -1;
    Model a = {2, 3}, b = {7, -1};
    /* The top level ran once, and each context has a script state of its own. */
    if (script->place(first, a.x, a.speed, &started) != LUMEN_OK || started != 1) goto done;
    result = 3;
    if (!(second = load(script)) || script->place(second, b.x, b.speed, &started) != LUMEN_OK || started != 1) goto done;
    result = 4;
    for (unsigned second_count = 0; second_count < 4; ++second_count)
        if (!frames(script, first, &a, 30, 0.25) || !frames(script, second, &b, 30, 0.125)) goto done;
    /* Text arrives as borrowed bytes, in one or more pieces. */
    result = 5;
    heard_length = 0;
    if (script->say(first, 42, &out) != LUMEN_OK || out != 42 || heard_length < 9 || !same(heard, "frame 42\n")) goto done;
    /* An uncaught error returns a status and leaves the script usable. */
    result = 6;
    char message[96];
    Status status = script->fail(first, 0.5, &out);
    if (status == LUMEN_OK || status == LUMEN_UNSUPPORTED || out != 42) goto done;
    lumen_v1_module_status(first, message, sizeof message);
    lumen_v1_take_error(first);
    if (!message[0]) goto done;
    a.x += 0.5;
    result = 7;
    if (!frames(script, first, &a, 30, 0.25) || !frames(script, second, &b, 30, 0.125)) goto done;
    result = 0;
done:
    if (second && lumen_v1_context_close(second) != 0 && !result) result = 8;
    if (lumen_v1_context_close(first) != 0 && !result) result = 8;
    lumen_console_give_back();
    return result;
}

#ifdef LUMEN_HOSTED
int main(void) {
    stack_bytes = 1u << 19;
    unsigned result = play(&scripts[0]);
    printf("%u\n", result);
    return result != 0;
}
#else
unsigned lumen_test_cases(unsigned char *codes, const uint32_t *heap) {
    unsigned count = sizeof scripts / sizeof scripts[0];
    lumen_arena_extend((void *)(uintptr_t)heap[0], heap[1]);
    stack_bytes = heap[2];
    /* Two contexts share the memory. */
    live_limit = live_objects(heap[1] / 2, GAME_LIVE);
    for (unsigned i = 0; i < count; ++i) codes[i] = (unsigned char)play(&scripts[i]);
    return count;
}
#endif
