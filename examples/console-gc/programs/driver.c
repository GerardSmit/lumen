/* Run a compiled program through the dynamic tier. Hosted, it is the whole
   executable and ends with 0 (finished), 1 (uncaught error), 77 (the runtime
   refused an operation) or 70 (no context). Without LUMEN_HOSTED, the
   generated table below is checked on a console, one code byte per program. */
#include "dynamic.h"

#ifndef LUMEN_PROGRAM_LIVE
#define LUMEN_PROGRAM_LIVE 262144u
#endif
#ifndef LUMEN_PROGRAM_CHUNKS
#define LUMEN_PROGRAM_CHUNKS 256u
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
#ifndef _WIN32
/* The prebuilt core library's unwind tables name it. The runtime aborts and never unwinds. */
void rust_eh_personality(void) {}
#endif
#include <time.h>
static double host_clock(uint32_t source) {
    struct timespec now;
#ifdef _WIN32
    if (!source) return (double)clock() / CLOCKS_PER_SEC;
    if (!timespec_get(&now, TIME_UTC)) return 0.0;
#else
    if (clock_gettime(source ? CLOCK_REALTIME : CLOCK_MONOTONIC, &now) != 0) return 0.0;
#endif
    return (double)now.tv_sec + (double)now.tv_nsec * 1e-9;
}
#endif

#ifndef LUMEN_HOSTED
extern void lumen_arena_extend(void *start, size_t bytes);
static uint32_t stack_bytes;
#endif

static Status execute(const Program *program, Output sink, char *message, uint32_t capacity) {
    Context *ctx = lumen_v1_context_new(LUMEN_PROGRAM_LIVE, LUMEN_PROGRAM_CHUNKS);
    if (!ctx) return NO_CONTEXT;
    lumen_v1_set_output(ctx, sink);
#ifdef LUMEN_HOSTED
    lumen_v1_set_clock(ctx, host_clock);
#endif
#ifdef LUMEN_HOSTED
    lumen_v1_set_stack(ctx, LUMEN_PROGRAM_STACK);
#else
    lumen_v1_set_stack(ctx, stack_bytes);
#endif
    Status status = program->open(ctx);
    if (status == LUMEN_OK) status = program->main(ctx);
    for (unsigned round = 0; status == LUMEN_OK && round < LUMEN_JOB_ROUNDS; ++round) {
        uint32_t ran = 0;
        status = lumen_v1_run_jobs(ctx, LUMEN_JOB_BATCH, &ran);
        if (!ran) break;
    }
    message[0] = 0;
    if (status != LUMEN_OK) {
        lumen_v1_module_status(ctx, message, capacity);
        message[capacity - 1] = 0;
        lumen_v1_take_error(ctx);
    }
    lumen_v1_context_close(ctx);
    return status;
}

#ifdef LUMEN_HOSTED
#include <stdio.h>
#include <stdlib.h>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#include <malloc.h>
#endif

/* malloc already aligns to two pointers; only larger alignments pay for _aligned_malloc's header. */
#define LUMEN_MALLOC_ALIGN (2 * sizeof(void *))

void *console_alloc(size_t size, size_t alignment) {
#ifdef _WIN32
    if (alignment <= LUMEN_MALLOC_ALIGN) return malloc(size ? size : 1);
    return _aligned_malloc(size, alignment);
#else
    if (alignment < sizeof(void *)) alignment = sizeof(void *);
    return aligned_alloc(alignment, (size + alignment - 1) / alignment * alignment);
#endif
}

void console_free(void *ptr, size_t size, size_t alignment) {
    (void)size;
#ifdef _WIN32
    if (alignment <= LUMEN_MALLOC_ALIGN) free(ptr);
    else _aligned_free(ptr);
#else
    (void)alignment;
    free(ptr);
#endif
}

void console_trace(const char *file, uint32_t length, uint32_t line) {
    fprintf(stderr, "panic at %.*s:%u\n", (int)length, file, (unsigned)line);
}

void console_panic(void) {
    fputs("lumen: runtime panic\n", stderr);
    fflush(stderr);
    _Exit(134);
}

static void emit(uint32_t channel, const uint8_t *bytes, uint32_t length) {
    fwrite(bytes, 1, length, channel == 1 ? stderr : stdout);
}

extern Status lumen_program_open(Context *);
extern Status lumen_program_main(Context *);
#ifdef LUMEN_NATIVE_MODULES
extern void lumen_console_register_modules(void);
#endif

int main(void) {
#ifdef _WIN32
    _setmode(_fileno(stdout), _O_BINARY);
    _setmode(_fileno(stderr), _O_BINARY);
#endif
#ifdef LUMEN_NATIVE_MODULES
    lumen_console_register_modules();
#endif
    static const Program program = {lumen_program_open, lumen_program_main, 0, 0, 0};
    char message[512];
    Status status = execute(&program, emit, message, sizeof message);
    fflush(stdout);
    if (status == NO_CONTEXT) {
        fputs("lumen: cannot create a context\n", stderr);
        return 70;
    }
    if (status != LUMEN_OK) {
        fprintf(stderr, "%s (status %u)\n", message[0] ? message : "uncaught error", (unsigned)status);
        return status == LUMEN_UNSUPPORTED ? 77 : 1;
    }
    return 0;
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
    for (unsigned i = 0; i < count; ++i) codes[i] = (unsigned char)check(&programs[i]);
    return count;
}
#endif
