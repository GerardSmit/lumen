/* Run a compiled program through the dynamic tier. Hosted, it is the whole
   executable and ends with 0 (finished), 1 (uncaught error), 77 (the runtime
   refused an operation) or 70 (no context). Without LUMEN_HOSTED, the
   generated table below is checked on a console, one code byte per program. */
#include "dynamic.h"

#ifndef LUMEN_PROGRAM_LIVE
#define LUMEN_PROGRAM_LIVE 262144u
#endif
#ifndef LUMEN_PROGRAM_CHUNKS
#ifdef LUMEN_HOSTED
/* Allow 32 MiB of base slab space on desktop. Chunks are allocated on demand. */
#define LUMEN_PROGRAM_CHUNKS 1024u
#else
#define LUMEN_PROGRAM_CHUNKS 256u
#endif
#endif
#if defined(LUMEN_HOSTED) && !defined(LUMEN_PROGRAM_STACK)
#define LUMEN_PROGRAM_STACK (14u << 20)
#endif
#define LUMEN_JOB_BATCH 256u
#define LUMEN_JOB_ROUNDS 65536u
#define NO_CONTEXT 0xffffffffu

typedef struct {
    Status (*open)(Context *);
    Status (*main)(Context *);
    const unsigned char *expected;
    uint32_t length;
    unsigned fails;
} Program;

#ifdef LUMEN_HOSTED
#include "hosted.h"
#endif

#ifndef LUMEN_HOSTED
extern void lumen_arena_extend(void *start, size_t bytes);
static uint32_t stack_bytes;
#endif
#if !defined(LUMEN_HOSTED) || defined(LUMEN_PROGRAM_HEAP)
static uint32_t live_limit;
#else
static const uint32_t live_limit = LUMEN_PROGRAM_LIVE;
#endif

#ifndef LUMEN_OUTPUT_ONLY
static Status execute(const Program *program, Output sink, char *message, uint32_t capacity) {
    Context *ctx = lumen_v1_context_new(live_limit, LUMEN_PROGRAM_CHUNKS);
    if (!ctx) {
        lumen_console_give_back();
        return NO_CONTEXT;
    }
    lumen_v1_set_output(ctx, sink);
#if defined(LUMEN_HOSTED) && !defined(LUMEN_NO_CLOCK)
    lumen_v1_set_clock(ctx, host_clock);
#endif
#ifdef LUMEN_HOSTED
    lumen_v1_set_stack(ctx, LUMEN_PROGRAM_STACK);
#else
    lumen_v1_set_stack(ctx, stack_bytes);
#endif
    Status status = program->open(ctx);
    if (status == LUMEN_OK) status = program->main(ctx);
#ifndef LUMEN_NO_JOBS
    for (unsigned round = 0; (status == LUMEN_OK || status == LUMEN_SUSPENDED) && round < LUMEN_JOB_ROUNDS; ++round) {
        uint32_t ran = 0;
        status = lumen_v1_run_jobs(ctx, LUMEN_JOB_BATCH, &ran);
        if (!ran) break;
    }
#endif
    message[0] = 0;
    if (status != LUMEN_OK) {
        lumen_v1_module_status(ctx, message, capacity);
        message[capacity - 1] = 0;
        lumen_v1_take_error(ctx);
    }
    Status closed = lumen_v1_context_close(ctx);
    /* The next program may have a different budget or host arena. */
    lumen_console_give_back();
    if (status == LUMEN_OK && closed != LUMEN_OK) {
        status = closed;
        const char *left = "the program ended and left objects behind";
        uint32_t at = 0;
        for (; left[at] && at + 1 < capacity; ++at) message[at] = left[at];
        message[at] = 0;
    }
    return status;
}
#endif

#ifdef LUMEN_HOSTED
#ifdef LUMEN_OUTPUT_ONLY
void lumen_host_write(uint32_t channel, const uint8_t *bytes, uint32_t length) {
#else
static void emit(uint32_t channel, const uint8_t *bytes, uint32_t length) {
#endif
    fwrite(bytes, 1, length, channel == 1 ? stderr : stdout);
}

#ifdef LUMEN_OUTPUT_ONLY
extern int lumen_program_start(void);
#else
extern Status lumen_program_open(Context *);
extern Status lumen_program_main(Context *);
extern void lumen_console_set_realloc(void *(*resize)(void *, size_t));
#ifdef LUMEN_NATIVE_MODULES
extern void lumen_console_register_modules(void);
#endif
#endif

int main(void) {
#ifdef LUMEN_PROGRAM_HEAP
    /* Both the old and new blocks must fit during a resize, as on a console. */
    live_limit = live_objects(LUMEN_PROGRAM_HEAP, LUMEN_PROGRAM_LIVE);
#elif !defined(LUMEN_OUTPUT_ONLY) && !defined(LUMEN_NO_CLASS_CACHE)
    lumen_console_set_realloc(realloc);
#endif
#ifdef _WIN32
    _setmode(_fileno(stdout), _O_BINARY);
    _setmode(_fileno(stderr), _O_BINARY);
#endif
#ifdef LUMEN_OUTPUT_ONLY
    return lumen_program_start();
#else
#ifdef LUMEN_NATIVE_MODULES
    lumen_console_register_modules();
#endif
    static const Program program = {lumen_program_open, lumen_program_main, 0, 0, 0};
    char message[512];
    Status status = execute(&program, emit, message, sizeof message);
    fflush(stdout);
#ifdef LUMEN_PROGRAM_HEAP
    fprintf(stderr, "heap budget=%zu peak=%zu retained=%zu refused=%zu\n",
            (size_t)LUMEN_PROGRAM_HEAP, heap_peak, heap_live, heap_refused);
    if (heap_live) return 71;
#endif
    if (status == NO_CONTEXT) {
        fputs("lumen: cannot create a context\n", stderr);
        return 70;
    }
    if (status != LUMEN_OK) {
        fprintf(stderr, "%s (status %u)\n", message[0] ? message : "uncaught error", (unsigned)status);
        return status == LUMEN_UNSUPPORTED ? 77 : 1;
    }
    return 0;
#endif
}
#else
#define LUMEN_CAPTURE 4096u

static unsigned char captured[LUMEN_CAPTURE];
static uint32_t captured_length;
static unsigned overflowed;

static void capture(uint32_t channel, const uint8_t *bytes, uint32_t length) {
    if (channel != 0) return;
    for (uint32_t i = 0; i < length; ++i) {
        if (captured_length == LUMEN_CAPTURE) {
            overflowed = 1;
            return;
        }
        captured[captured_length++] = bytes[i];
    }
}

/* 0 passed, 1 wrong output, 3 wrong status, 4 refused by the runtime, 5 no context. */
static unsigned check(const Program *program) {
    char message[96];
    captured_length = 0;
    overflowed = 0;
    Status status = execute(program, capture, message, sizeof message);
    if (status == NO_CONTEXT) return 5;
    if (status == LUMEN_UNSUPPORTED) return 4;
    if ((status != LUMEN_OK) != (program->fails != 0)) return 3;
    if (overflowed || captured_length != program->length) return 1;
    for (uint32_t i = 0; i < captured_length; ++i)
        if (captured[i] != program->expected[i]) return 1;
    return 0;
}

/* DECLARATIONS */

static const Program programs[] = {
    /* PROGRAMS */
};

unsigned lumen_test_cases(unsigned char *codes, const uint32_t *heap) {
    unsigned count = sizeof programs / sizeof programs[0];
    lumen_arena_extend((void *)(uintptr_t)heap[0], heap[1]);
    stack_bytes = heap[2];
    live_limit = live_objects(heap[1], LUMEN_PROGRAM_LIVE);
    for (unsigned i = 0; i < count; ++i) codes[i] = (unsigned char)check(&programs[i]);
    return count;
}
#endif
