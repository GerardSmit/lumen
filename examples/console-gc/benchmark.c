#include "benchmark.h"
#include "console_gc.h"

static void record_max(uint32_t *maximum, uint32_t sample) {
    if (*maximum < sample)
        *maximum = sample;
}

static lumen_actor *create_ring(lumen_scene *scene, unsigned actors) {
    lumen_actor *root = lumen_actor_new(scene, 0);
    if (!root)
        return NULL;
    lumen_actor *tail = root;
    lumen_actor_retain(tail);
    for (unsigned i = 1; i < actors; ++i) {
        lumen_actor *next = lumen_actor_new(scene, i);
        if (!next || !lumen_actor_link(scene, tail, next)) {
            lumen_actor_release(next);
            lumen_actor_release(tail);
            lumen_actor_release(root);
            return NULL;
        }
        lumen_actor_release(tail);
        tail = next;
    }
    int linked = lumen_actor_link(scene, tail, root);
    lumen_actor_release(tail);
    if (!linked) {
        lumen_actor_release(root);
        return NULL;
    }
    return root;
}

static int measure(struct lumen_measurements *out, uint32_t (*ticks)(void),
                   unsigned actors, unsigned temporaries, unsigned work) {
    *out = (struct lumen_measurements){0};
    lumen_scene *scene = lumen_scene_open(256, 1);
    if (!scene)
        return 1;
    int result = 2;
    lumen_actor *actor = create_ring(scene, actors);
    if (!actor)
        goto cleanup;
    for (unsigned frame = 0; frame < LUMEN_FRAMES; ++frame) {
        uint32_t start = ticks();
        /* Every update transfers the only external root to the next actor. */
        for (unsigned i = 0; i < actors; ++i) {
            uint32_t x = lumen_actor_position(actor);
            double updated = lumen_move(x, 1.0);
            result = 3;
            if (updated != (double)((i + frame + 1) & 255))
                goto cleanup;
            lumen_actor_set_position(actor, (uint32_t)updated);
            lumen_actor *next = lumen_actor_next(actor);
            lumen_actor_release(actor);
            actor = next;
            if (!actor)
                goto cleanup;
        }
        /* Make short-lived cycles that reference counting alone cannot free. */
        result = 4;
        for (unsigned i = 0; i < temporaries; ++i) {
            lumen_actor *temporary = lumen_actor_new(scene, i);
            int linked = temporary && lumen_actor_link(scene, temporary, temporary);
            lumen_actor_release(temporary);
            if (!linked)
                goto cleanup;
        }
        uint32_t live = (uint32_t)lumen_scene_count(scene);
        record_max(&out->peak_live, live);
#ifdef __NDS__
        out->live_before_poll[frame] = (uint16_t)live;
#endif
        uint32_t poll = ticks();
        int finished = lumen_scene_step(scene, work);
        uint32_t end = ticks();
        result = 5;
        if (finished < 0 || lumen_scene_count(scene) < actors)
            goto cleanup;
        if (finished)
            ++out->collections;
        record_max(finished ? &out->max_finish : &out->max_probe, end - poll);
        record_max(&out->max_frame, end - start);
    }
    result = out->collections ? 0 : 6;

cleanup:
    {
        uint32_t start = ticks();
        lumen_actor_release(actor);
        if (!lumen_scene_close(scene))
            result = 7;
        out->unload = ticks() - start;
    }
    return result;
}

int lumen_benchmark(struct lumen_measurements *out, uint32_t (*ticks)(void)) {
    return measure(out, ticks, LUMEN_ACTORS, LUMEN_TEMPORARIES, 128);
}

#if defined(LUMEN_GBA) || defined(LUMEN_MD)
int lumen_benchmark_small(struct lumen_measurements *out, uint32_t (*ticks)(void)) {
    return measure(out, ticks, LUMEN_SMALL_ACTORS, LUMEN_SMALL_TEMPORARIES, LUMEN_SMALL_WORK);
}
#endif
