#ifndef LUMEN_CONSOLE_GC_H
#define LUMEN_CONSOLE_GC_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

/* Host hooks. Return NULL on failure. The block must be unique, aligned to
   alignment (a power of two, up to 32768 here) and valid until console_free.
   Do not unwind across this boundary. console_panic must never return. */
void *console_alloc(size_t size, size_t alignment);
void console_free(void *ptr, size_t size, size_t alignment);
void console_panic(void);

/* With class-cache, an optional resize hook for uncached console_alloc
   blocks of alignment <= sizeof(void *). Install on the sole thread before
   any allocation. As for realloc, NULL leaves the old block intact and a
   successful replacement preserves the common prefix and alignment.
   Without a hook, growth uses console_alloc and console_free. */
void lumen_console_set_realloc(void *(*resize)(void *, size_t));

/* Give the free blocks that class-cache keeps for reuse back to console_free.
   Closing a scene does this. A host that ran a program can do it afterwards. */
void lumen_console_give_back(void);

/* arena.c only: continue in this block once the fixed arena is full. It must
   outlive every context. */
void lumen_arena_extend(void *start, size_t bytes);

/* With Cargo feature kernel, provide the compiled movement function. */
double lumen_move(double position, double speed);

/* A typed example of the C ABI for one managed payload. Run on a single
   thread, with no reentry from the allocator. Pass only live pointers.
   Use fallible-init to handle allocation failures during heap setup. */
typedef struct lumen_scene lumen_scene;
typedef struct lumen_actor lumen_actor;

/* Reserve one handle per possible actor. Zero limits are invalid.
   NULL means invalid limits or a failed allocation. */
lumen_scene *lumen_scene_open(size_t max_actors, size_t max_chunks);
/* As above, with 1..64 zero-initialized doubles in every actor's slot.
   The scene reserves one size class rounded up to a power of two fields.
   The slab limit can prevent reaching max_actors. */
lumen_scene *lumen_scene_open_fields(size_t max_actors, size_t max_chunks, size_t fields);
/* Reserve 1..512 zeroed bytes of numeric component storage per actor.
   The allocation is eight-byte aligned. No VM offsets are exposed. */
lumen_scene *lumen_scene_open_bytes(size_t max_actors, size_t max_chunks, size_t bytes);
size_t lumen_scene_count(const lumen_scene *scene);
/* 1 = complete, 0 = more work, -1 = workspace error. */
int32_t lumen_scene_step(lumen_scene *scene, size_t work);
int32_t lumen_scene_collect(lumen_scene *scene);
/* Collect and destroy. Returns 0 and leaves the scene usable if roots remain.
   After a successful close (1), the scene pointer is invalid. */
int32_t lumen_scene_close(lumen_scene *scene);

/* new and next each return one owned reference, or NULL. If new fails,
   release unneeded roots, collect and retry. Allocation never polls. */
lumen_actor *lumen_actor_new(lumen_scene *scene, uint32_t position);
lumen_actor *lumen_actor_next(const lumen_actor *actor);
/* Borrow the contiguous data for a native update. The caller must own the
   actor for the entire borrow. Access only expected_fields doubles and
   never store an address or handle in them. NULL on a different scene,
   NULL actor, bare actor or a mismatched field count. */
double *lumen_actor_fields(const lumen_scene *scene, lumen_actor *actor, size_t expected_fields);
/* Borrow exactly the reserved byte count for a plain numeric value.
   Keep the actor rooted throughout the call and borrow again after a poll.
   Do not store pointers or managed links here. Mismatches return NULL. */
void *lumen_actor_storage(const lumen_scene *scene, lumen_actor *actor, size_t expected_bytes);
/* Retain for an additional native owner. Release exactly once per owner.
   Both operations accept NULL. Other calls borrow their actor arguments. */
void lumen_actor_retain(const lumen_actor *actor);
void lumen_actor_release(const lumen_actor *actor);
uint32_t lumen_actor_position(const lumen_actor *actor);
void lumen_actor_set_position(lumen_actor *actor, uint32_t position);
/* Replace a strong field, retaining next before releasing the old edge.
   NULL clears the field. Foreign-scene pointers return 0 without a store. */
int32_t lumen_actor_link(const lumen_scene *scene, lumen_actor *actor, lumen_actor *next);

/* Called by the host. Zero means that both collection and teardown passed. */
uint32_t lumen_gc_probe(void);
/* Optional C caller and two-pass fixed-arena test. */
/* One native update per frame. Use a matching C ABI, with no heap reentry
   or unwinding from the callback. */
typedef double (*lumen_update)(double position, double speed);
uint32_t lumen_run_scene(lumen_update update);
/* The array is the live actor's own pair [speed, x], borrowed for one
   non-reentrant call. Write x += speed and return x. Never save the pointer. */
typedef double (*lumen_record_update)(double *fields);
uint32_t lumen_run_record(lumen_record_update update);
uint32_t lumen_scene_example(void);
uint32_t lumen_arena_example(void);

#ifdef __cplusplus
}
#endif
#endif
