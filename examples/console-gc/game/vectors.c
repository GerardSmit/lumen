/* Run the native component on an actor in the same fixed-slab GC as the
   other game example. All values are exact binary fractions so this check
   also works on soft-float processors and big-endian consoles. */
#include "console_gc.h"
#include "game.h"

enum { X, Y, Z, VX, VY, VZ, FLOOR_Y, RESTITUTION, WIDTH };
#define STORAGE (WIDTH * sizeof(float))

unsigned lumen_check_game(void) {
    lumen_scene *scene = lumen_scene_open_bytes(2, 1, STORAGE);
    if (!scene)
        return 1;
    lumen_actor *actor = lumen_actor_new(scene, 42);
    unsigned result = 2;
    float *p = lumen_actor_storage(scene, actor, STORAGE);
    if (!p || lumen_actor_storage(scene, actor, STORAGE - 4))
        goto done;
    p[X] = 4;
    p[Y] = 0.25f;
    p[Z] = -1;
    p[VX] = 2;
    p[VY] = -4;
    p[VZ] = 1;
    p[FLOOR_Y] = 0;
    p[RESTITUTION] = 0.5f;

    /* The out buffer may alias either by-value input. Verify the adjacent
       velocity and collision data survive a three-float write. */
    result = 3;
    lumen_game_predict(p, p + VX, 0.0625f, p);
    if (p[X] != 4.125f || p[Y] != 0 || p[Z] != -0.9375f || p[VX] != 2)
        goto done;
    lumen_game_tick(p, 0.25f, 0);
    if (p[Y] != 0 || p[VY] != -4)
        goto done;

    result = 4;
    lumen_game_tick(p, 0.25f, 1);
    if (p[Y] != 0 || p[VY] != 2)
        goto done;
    lumen_actor *tmp = lumen_actor_new(scene, 99);
    int linked = tmp && lumen_actor_link(scene, tmp, tmp);
    lumen_actor_release(tmp);
    if (!linked || lumen_scene_collect(scene) != 1 || lumen_scene_count(scene) != 1)
        goto done;

    result = 5;
    for (unsigned frame = 0; frame < 64; ++frame) {
        p = lumen_actor_storage(scene, actor, STORAGE);
        if (!p)
            goto done;
        lumen_game_tick(p, 0.25f, 2);
        if (lumen_scene_step(scene, 1) < 0)
            goto done;
    }
    result = 6;
    p = lumen_actor_storage(scene, actor, STORAGE);
    if (!p || p[X] != 68.625f || p[Y] != 64 || p[Z] != 31.3125f ||
        p[VX] != 2 || p[VY] != 2 || p[VZ] != 1 ||
        p[FLOOR_Y] != 0 || p[RESTITUTION] != 0.5f ||
        lumen_actor_position(actor) != 42)
        goto done;
    result = 0;
done:
    lumen_actor_release(actor);
    return lumen_scene_close(scene) ? result : 7;
}
