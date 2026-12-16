/* Runs once inside the console image. The handlers share the actors.
   Only counted handles survive a call into the collector. */
#include "console_gc.h"
#include "game.h"

static int finish_step(lumen_scene *scene) {
    int complete = 0;
    for (unsigned poll = 0; !complete && poll < 32; ++poll)
        complete = lumen_scene_step(scene, 1);
    return complete == 1;
}

typedef double (*collision)(double *a, double *b, double dt);

static unsigned check_collisions(lumen_scene *scene, lumen_actor *player) {
    static const collision handlers[] = {
        lumen_game_collide_js, lumen_game_collide_py, lumen_game_collide_ts,
        lumen_game_collide_lua, lumen_game_collide_luau, lumen_game_collide_gd,
        lumen_game_collide_pas, lumen_game_collide_cil
    };
    /* Reuse the slot freed earlier. The second actor only has a managed
       owner during the next collection, then we borrow both field arrays. */
    lumen_actor *other = lumen_actor_new(scene, 7);
    int linked = other && lumen_actor_link(scene, player, other) &&
                 lumen_actor_link(scene, other, player);
    lumen_actor_release(other);
    if (!linked || !finish_step(scene) || lumen_scene_count(scene) != 2)
        return 7;
    other = lumen_actor_next(player);
    double *a = lumen_actor_fields(scene, player, LUMEN_FIELD_COUNT);
    double *b = lumen_actor_fields(scene, other, LUMEN_FIELD_COUNT);
    unsigned result = 8;
    if (!a || !b || a == b || lumen_actor_position(other) != 7 ||
        b[lumen_field_limit] != 0.0 || b[lumen_field_x] != 0.0 ||
        b[lumen_field_speed] != 0.0)
        goto done;
    for (unsigned i = 0; i < sizeof handlers / sizeof handlers[0]; ++i) {
        result = 10 + i;
        a[lumen_field_x] = 2.0;
        a[lumen_field_speed] = -1.0;
        b[lumen_field_x] = 6.0;
        b[lumen_field_speed] = 3.0;
        if (handlers[i](a, b, 0.5) != 9.0 ||
            a[lumen_field_x] != 3.5 || b[lumen_field_x] != 5.5 ||
            a[lumen_field_speed] != 3.0 || b[lumen_field_speed] != -1.0)
            goto done;
        /* Both writes must be observed when the pointers alias. */
        result = 20 + i;
        if (handlers[i](a, a, 0.25) != 10.0 ||
            a[lumen_field_x] != 5.0 || b[lumen_field_x] != 5.5 ||
            a[lumen_field_limit] != 8.0 || b[lumen_field_limit] != 0.0)
            goto done;
    }
    result = 0;
done:
    lumen_actor_release(other);
    return result;
}

unsigned lumen_check_game(void) {
    lumen_scene *scene = lumen_scene_open_fields(2, 1, LUMEN_FIELD_COUNT);
    if (!scene)
        return 1;
    lumen_actor *actor = lumen_actor_new(scene, 42);
    unsigned result = 2;
    double *p = lumen_actor_fields(scene, actor, LUMEN_FIELD_COUNT);
    if (!p || !lumen_actor_link(scene, actor, actor))
        goto done;

    p[lumen_field_limit] = 8.0;
    p[lumen_field_speed] = 4.0;
    p[lumen_field_x] = 2.0;
    result = 3;
    if (lumen_game_damp(p, 0.5) != 2.0 || lumen_game_drive(p, 2.0, 1.0) != 6.0)
        goto done;
    if (lumen_game_drive(p, 0.0, 1.0) != 8.0 || p[lumen_field_speed] != -4.0)
        goto done;

    /* Simulate a level transition, keeping the player and discarding a
       separate self-cycle while a native reference to the player exists. */
    result = 4;
    lumen_actor *temp = lumen_actor_new(scene, 99);
    double *scratch = lumen_actor_fields(scene, temp, LUMEN_FIELD_COUNT);
    if (scratch)
        scratch[lumen_field_speed] = 123.0;
    int linked = scratch && lumen_actor_link(scene, temp, temp);
    lumen_actor_release(temp);
    if (!linked || !finish_step(scene) ||
        lumen_scene_count(scene) != 1 || lumen_actor_position(actor) != 42)
        goto done;
    p = lumen_actor_fields(scene, actor, LUMEN_FIELD_COUNT);
    result = 5;
    if (!p || lumen_game_damp(p, 0.25) != -1.0)
        goto done;
    if (lumen_game_step_ts(p) != 7.0 || lumen_game_step_lua(p) != 6.0 ||
        lumen_game_step_luau(p) != 5.0 || lumen_game_step_gd(p) != 4.0 ||
        lumen_game_step_pas(p) != 3.0 || lumen_game_step_cil(p) != 2.0)
        goto done;
    if (p[lumen_field_x] == 2.0 && p[lumen_field_limit] == 8.0)
        result = check_collisions(scene, actor);
done:
    lumen_actor_release(actor);
    return lumen_scene_close(scene) ? result : 6;
}
