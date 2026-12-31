/* Minimal platform hooks for one active scene. Compile with
   -DLUMEN_SLAB_BYTES=8192 (minimal) or 32768 (embedded). The linker must
   honor the slab alignment and startup must zero .bss. For loaders that
   relocate data at runtime, define LUMEN_RELOCATABLE to align in place. */
#include "console_gc.h"

#if LUMEN_SLAB_BYTES != 8192 && LUMEN_SLAB_BYTES != 32768
#error "Choose the same slab size as the Rust archive"
#endif

/* Keep the slab first in one allocation. If the compiler emits these as
   separate globals it can place a byte ahead of the slab, wasting almost
   a full chunk on alignment. Align the variable and leave the type small. */
struct scene_storage {
#ifdef LUMEN_RELOCATABLE
    unsigned char slab[2 * LUMEN_SLAB_BYTES - 1];
#else
    unsigned char slab[LUMEN_SLAB_BYTES];
#endif
    unsigned char storage[4096];
    size_t used, outstanding;
    int slab_active;
    /* Storage beyond the fixed arena: fixed-size units with one used byte each. */
    struct {
        unsigned char *used, *start;
        size_t units;
    } region;
};
#ifdef LUMEN_RELOCATABLE
struct scene_storage lumen_pool;
#else
struct scene_storage lumen_pool __attribute__((aligned(LUMEN_SLAB_BYTES)));
#endif

/* The size of a unit of the region. */
#define UNIT 1024u

void lumen_arena_extend(void *start, size_t bytes) {
    size_t units = bytes > 2 * UNIT ? (bytes - UNIT) / (UNIT + 1) : 0;
    lumen_pool.region.used = start;
    lumen_pool.region.start = (unsigned char *)(((uintptr_t)start + units + UNIT - 1) & ~(uintptr_t)(UNIT - 1));
    lumen_pool.region.units = units;
    for (size_t i = 0; i < units; ++i) lumen_pool.region.used[i] = 0;
}

static int pooled(const void *ptr) {
    return (uintptr_t)ptr - (uintptr_t)&lumen_pool < sizeof lumen_pool;
}

static void *grow(size_t bytes, size_t alignment) {
    size_t count = (bytes + UNIT - 1) / UNIT, step = alignment > UNIT ? alignment / UNIT : 1;
    if (!count) count = 1;
    size_t at = ((0 - (uintptr_t)lumen_pool.region.start) & (alignment - 1)) / UNIT;
    while (at < lumen_pool.region.units && count <= lumen_pool.region.units - at) {
        size_t n = 0;
        while (n < count && !lumen_pool.region.used[at + n]) ++n;
        if (n == count) {
            while (n) lumen_pool.region.used[at + --n] = 1;
            return lumen_pool.region.start + at * UNIT;
        }
        at += (n / step + 1) * step;
    }
    return NULL;
}

static void shrink(void *ptr, size_t bytes) {
    size_t at = (size_t)((unsigned char *)ptr - lumen_pool.region.start) / UNIT, count = (bytes + UNIT - 1) / UNIT;
    if (!count) count = 1;
    while (count) lumen_pool.region.used[at + --count] = 0;
}

static void *slab_start(void) {
#ifdef LUMEN_RELOCATABLE
    size_t pad = (0 - (uintptr_t)lumen_pool.slab) & (LUMEN_SLAB_BYTES - 1);
    return lumen_pool.slab + pad;
#else
    return lumen_pool.slab;
#endif
}

void *console_alloc(size_t bytes, size_t alignment) {
    if (bytes == LUMEN_SLAB_BYTES && alignment == LUMEN_SLAB_BYTES) {
        if (lumen_pool.slab_active)
            return grow(bytes, alignment);
        /* Verify the loaded address even if the compiler assumes alignment. */
        volatile uintptr_t address = (uintptr_t)slab_start();
        if (address & (LUMEN_SLAB_BYTES - 1))
            return NULL;
        lumen_pool.slab_active = 1;
        return slab_start();
    }
    /* One bump arena for scene metadata and the fixed GC workspace.
       No per-block headers. Reclaim it as a whole after the final free. */
    size_t left = sizeof lumen_pool.storage - lumen_pool.used;
    size_t pad = (0 - (uintptr_t)(lumen_pool.storage + lumen_pool.used)) & (alignment - 1);
    if (pad > left || bytes > left - pad)
        return grow(bytes, alignment);
    unsigned char *ptr = lumen_pool.storage + lumen_pool.used + pad;
    lumen_pool.used += pad + bytes;
    ++lumen_pool.outstanding;
    return ptr;
}

void console_free(void *ptr, size_t bytes, size_t alignment) {
    (void)alignment;
    if (!pooled(ptr)) {
        shrink(ptr, bytes);
    } else if (ptr == slab_start()) {
        lumen_pool.slab_active = 0;
    } else if (--lumen_pool.outstanding == 0) {
        lumen_pool.used = 0;
    }
}

void console_panic(void) {
    /* Replace with the SDK's fatal-error routine if available. */
    __builtin_trap();
}

/* Exercise the complete C caller with the same region across scene loads. */
uint32_t lumen_arena_example(void) {
    for (unsigned pass = 0; pass < 2; ++pass) {
        uint32_t result = lumen_scene_example();
        if (result)
            return result;
        if (lumen_pool.used || lumen_pool.outstanding || lumen_pool.slab_active)
            return 10;
    }
    return 0;
}
