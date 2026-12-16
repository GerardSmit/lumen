/* Example native caller. Link with the console hooks, the Rust archive and
   the C ABI update function emitted by Lumen from move.luau. */
#include "console_gc.h"

uint32_t lumen_scene_example(void) {
    return lumen_run_scene(lumen_move);
}

uint32_t lumen_run_scene(lumen_update update) {
    if (!update)
        return 10;
    lumen_scene *scene = lumen_scene_open(256, 1);
    if (!scene)
        return 1;

    lumen_actor *leader = lumen_actor_new(scene, 254);
    if (!leader) {
        lumen_scene_close(scene);
        return 2;
    }
    lumen_actor *follower = lumen_actor_new(scene, 251);
    uint32_t status = 3;
    lumen_actor *active = leader;
    int linked = follower && lumen_actor_link(scene, leader, follower) &&
                 lumen_actor_link(scene, follower, leader);
    lumen_actor_release(follower);
    if (!linked)
        goto cleanup;

    /* The active actor is the only external root. Move that root across
       the graph and poll the collector after each call to the game code. */
    for (unsigned frame = 0; frame < 64; ++frame) {
        uint32_t previous = lumen_actor_position(active);
        double updated = update(previous, 1.0);
        status = 4;
        if (updated != (double)((previous + 1) & 255))
            goto cleanup;
        lumen_actor_set_position(active, (uint32_t)updated);

        lumen_actor *next = lumen_actor_next(active);
        lumen_actor_release(active);
        active = next;
        status = 5;
        if (!active || lumen_scene_step(scene, 1) < 0 || lumen_scene_count(scene) != 2)
            goto cleanup;
    }
    status = 6;
    if (active != leader || lumen_actor_position(active) != 30)
        goto cleanup;

    /* An explicit native owner must keep the graph alive at scene close. */
    lumen_actor_retain(active);
    lumen_actor_release(active);
    if (lumen_scene_close(scene) != 0)
        return 7;
    status = 0;

cleanup:
    lumen_actor_release(active);
    if (lumen_scene_collect(scene) != 1 || lumen_scene_count(scene) != 0)
        status = 8;
    return lumen_scene_close(scene) == 1 ? status : 9;
}
