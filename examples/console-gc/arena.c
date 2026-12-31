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
struct hole {
    size_t bytes;
    struct hole *next;
};

struct scene_storage {
#ifdef LUMEN_RELOCATABLE
    unsigned char slab[2 * LUMEN_SLAB_BYTES - 1];
#else
    unsigned char slab[LUMEN_SLAB_BYTES];
#endif
    unsigned char storage[4096];
    size_t used, outstanding;
    int slab_active;
    /* What is free of the storage beyond the fixed arena, by address. Neighbors are one hole. */
    struct hole *holes;
};
#ifdef LUMEN_RELOCATABLE
struct scene_storage lumen_pool;
#else
struct scene_storage lumen_pool __attribute__((aligned(LUMEN_SLAB_BYTES)));
#endif

/* Blocks of that storage begin and end at multiples of this. A hole fits in the least one. */
#define UNIT 16u

static size_t units(size_t bytes) { return bytes ? (bytes + UNIT - 1) & ~(size_t)(UNIT - 1) : UNIT; }

static void shrink(void *ptr, size_t bytes) {
    struct hole *freed = ptr, *before = NULL, *after = lumen_pool.holes;
    while (after && (uintptr_t)after < (uintptr_t)freed) {
        before = after;
        after = after->next;
    }
    freed->bytes = units(bytes);
    freed->next = after;
    if (after && (unsigned char *)freed + freed->bytes == (unsigned char *)after) {
        freed->bytes += after->bytes;
        freed->next = after->next;
    }
    if (!before) {
        lumen_pool.holes = freed;
    } else if ((unsigned char *)before + before->bytes == (unsigned char *)freed) {
        before->bytes += freed->bytes;
        before->next = freed->next;
    } else {
        before->next = freed;
    }
}

void lumen_arena_extend(void *start, size_t bytes) {
    size_t pad = (0 - (uintptr_t)start) & (UNIT - 1);
    lumen_pool.holes = NULL;
    if (bytes >= pad + UNIT) shrink((unsigned char *)start + pad, (bytes - pad) & ~(size_t)(UNIT - 1));
}

static int pooled(const void *ptr) {
    return (uintptr_t)ptr - (uintptr_t)&lumen_pool < sizeof lumen_pool;
}

/* The first place that fits, but the last one for slabs, so that small blocks do not split the room for them. */
static void *grow(size_t bytes, size_t alignment) {
    struct hole **at = NULL;
    unsigned char *place = NULL;
    size_t need = units(bytes);
    if (need < bytes) return NULL;
    if (alignment < UNIT) alignment = UNIT;
    for (struct hole **link = &lumen_pool.holes; *link; link = &(*link)->next) {
        uintptr_t start = (uintptr_t)*link, end = start + (*link)->bytes;
        if (need > (*link)->bytes) continue;
        uintptr_t fit = alignment > UNIT ? (end - need) & ~(uintptr_t)(alignment - 1)
                                         : start;
        if (fit < start) continue;
        at = link;
        place = (unsigned char *)*link + (fit - start);
        if (alignment == UNIT) break;
    }
    if (!at) return NULL;
    struct hole *hole = *at;
    size_t before = (size_t)(place - (unsigned char *)hole), after = hole->bytes - before - need;
    if (after) {
        struct hole *rest = (struct hole *)(place + need);
        rest->bytes = after;
        rest->next = hole->next;
        hole->next = rest;
    }
    if (before) hole->bytes = before;
    else *at = hole->next;
    return place;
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
