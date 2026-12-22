# Test compiled game updates

The builder for these fixtures, [library.py](library.py), compiles each function
as a standalone export (`--llvm-exports`). The Lumen CLI no longer has that
option, so the builder stops at the compile step. The actor ownership rules
below still apply to the C API.

These fixtures check native calls, data layout and GC ownership with a
small test host. The manifests, actor functions and generated headers
belong to the test harness. They define no public game API. See the
[ownership boundaries](../../docs/portable-runtime.md#ownership).

[drive.js](game/drive.js) moves a player, limits its position and reverses
its velocity on impact. [damp.py](game/damp.py) changes its velocity. Both
functions work on the same actor. [check.c](game/check.c) keeps one player
alive while a temporary actor is collected. TypeScript, Lua, Luau,
GDScript and Pascal then advance the player in turn. Finally, all
seven inputs simulate a collision between the player and a second actor.
The actors exchange velocities and move for the rest of the frame.

`library.py` reads a JSON manifest like [game.json](game/game.json). Each
entry names a source file, a function, the argument types and the result.
`record_fields` gives the field order that every function shares. The builder
would write one native object per target and a `game.h` with the C signatures
and field names.

## Own the actor

The following example assumes a live scene, one owned player and the
manifest above. The caller creates the scene with
`lumen_scene_open_fields(2, 1, LUMEN_FIELD_COUNT)` and obtains a player
with `lumen_actor_new(scene, 42)`. Check both for `NULL`. Set the initial
`limit`, `speed` and `x` to 8, 4 and 2. A call to `update` returns 1
with `x` equal to 6.

```c
#include "console_gc.h"
#include "game.h"

int update(lumen_scene *scene, lumen_actor *player) {
    double *p = lumen_actor_fields(scene, player, LUMEN_FIELD_COUNT);
    if (!p)
        return 0;
    lumen_game_damp(p, 0.5);
    lumen_game_drive(p, 2.0, 1.0);
    return lumen_scene_step(scene, 1) >= 0;
}
```

- Hold the counted actor handle for the entire call. Use the field pointer
  only for the numeric updates. Acquire a fresh borrow after polling.
  Store managed links with `lumen_actor_link`. Keep addresses out of the
  numeric fields.
- Each actor in this scene includes zero-initialized space in its own
  slab slot. Three fields use the four-double class, or 32 bytes after
  the aligned payload. There is no separate per-actor array allocation.
  The bare `lumen_scene_open` path omits this space. The scene reserves
  collector workspace for its actor limit. Slab capacity may be lower.
- If allocation fails, release unneeded owners, collect at a safe point
  and check the retry. Continuous failure means the game must adapt its
  workload or storage. A zero step result means more work remains. The
  final verification is synchronous. Call `lumen_actor_release` once per
  owner and check `lumen_scene_close` at level unload.
- Use the target ABI throughout. The [SDK linker details](README.md#linker-details)
  cover the PSP and N64 bridges and the separate Mega Drive module. Keep
  the C client and double arguments inside those modules. For N64 use
  the software floating-point build. For subnormal-sensitive code on
  PowerPC and ARM, preserve the [required floating-point mode](TESTING.md#test262).

## Update two actors together

Add this entry to `functions` in the small example and include
`"collide_js"` in `explicit_params` for its untyped time step.

```json
{"collide_js": ["drive.js", "lumen_collide", ["F64*", "F64*", "F64"], "F64"]}
```

Both pointers use the same field order. Acquire an owned reference to the next
actor before accessing its fields.

```c
int collide(lumen_scene *scene, lumen_actor *player, double dt) {
    lumen_actor *other = lumen_actor_next(player);
    double *a = lumen_actor_fields(scene, player, LUMEN_FIELD_COUNT);
    double *b = lumen_actor_fields(scene, other, LUMEN_FIELD_COUNT);
    int ok = a && b;
    if (ok)
        lumen_game_collide_js(a, b, dt);
    lumen_actor_release(other);
    return ok;
}
```

If `player` links to itself, the two arguments refer to the same array.
The example deliberately permits both updates to affect that array.
Check `other != player` as well if your game should ignore self-collisions.
For Pascal, use `var` parameters of the same record type.

## Run the game as a console test

`library.py --test` takes a freestanding C file that defines
`unsigned lumen_check_game(void)`, as the example [client](game/check.c) does.
It needs the standalone export, so this test cannot be built now.
