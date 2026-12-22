# Script a game from C

A C game can own one compiled script per actor. [check.c](game/check.c) is such
a game loop. It loads a script of every language in two contexts, runs 150 frames
in each and compares every position with the same motion in C. [game.py](game.py) compiles the
scripts, links them with the loop and runs the result.

These files are a test. They define no public game API. See the
[ownership boundaries](../../docs/portable-runtime.md#ownership).

## Run the loop

The CLI needs the LLVM backend and every frontend. The first run builds the
runtime archive for this machine.

```sh
python -B examples/console-gc/game.py --lumen target/debug/lumen-cli --target-dir target/console-programs
```

Use `--language` to select scripts. For a console, write a case batch and boot it
with archives that hold the dynamic runtime.

```sh
python -B examples/console-gc/game.py --lumen target/debug/lumen-cli --only gc \
  --services dynamic-codecs --out target/game/exports --target-dir target/game/work
python -B examples/console-gc/ci.py --target-dir target/game --only gc \
  --archive-dir target/consoles --cases target/game/exports
```

`--services` names the optional services in those archives. They are Cargo
features of the [runtime library](Cargo.toml). The loop leaves out a script that needs another one. It also
leaves out a script whose code does not fit in the memory of the console, and
prints both. DS and GameCube are the consoles with this test.

## Write the script

Each script keeps its state in its own variables. [actor.luau](game/actor.luau),
[actor.lua](game/actor.lua), [actor.js](game/actor.js), [actor.ts](game/actor.ts),
[actor.py](game/actor.py), [actor.gd](game/actor.gd) and
[actor.pas](game/actor.pas) define the same four functions.

| Function | What it does | What the loop checks |
|---|---|---|
| `place(position, velocity)` | Set the actor, return how often the top level ran | The top level ran once |
| `step(dt)` | Move the actor and bounce at the limit | Every position |
| `say(n)` | Print `frame N` | The text reaches the C output callback |
| `fail(n)` | Move the actor, then raise an error | C gets an error status and the script still works |

`--llvm-dynamic-export NAME/ARITY` exports a function of the program.
The C signature takes a context, one `double` per parameter and a pointer for the
result.

```c
Status step(Context *ctx, double dt, double *out);
```

Every script defines the same names. `game.py` renames them in the bitcode, so
several scripts fit in one image.

A parameter with a declared type gets a value of that type. For example, an `Integer`
parameter in Pascal receives an integer. The call returns an error status when the
number does not fit the type. A parameter that holds text or an object cannot be
exported this way. The compiler reports it.

## Own the script

Give each actor its own context. The program entry runs the top level once and
keeps the variables in the context. Closing the context frees the script, its
objects and its variables.

```c
Context *ctx = lumen_v1_context_new(16384, 64);
if (!ctx || lumen_program_open(ctx) != LUMEN_OK || lumen_program_main(ctx) != LUMEN_OK)
    return 0;
double x;
if (step(ctx, 0.5, &x) != LUMEN_OK)
    lumen_v1_take_error(ctx);
lumen_v1_context_close(ctx);
```

- Set the output, stack and clock callbacks before the program entry.
- Take the error after a failed call. The context stays usable.
- One thread owns a context. Different contexts share no objects.

## Own an actor

The [heap API](console_gc.h) is for a game that keeps its objects in C and uses
only the collector. The scene owns actors with up to 64 numeric fields each. A
native update gets the address of the fields and never sees a handle.

```c
#include "console_gc.h"

double advance(double *fields, double dt);

int update(lumen_scene *scene, lumen_actor *player) {
    double *p = lumen_actor_fields(scene, player, 3);
    if (!p)
        return 0;
    advance(p, 1.0);
    return lumen_scene_step(scene, 1) >= 0;
}
```

The caller creates the scene with `lumen_scene_open_fields(2, 1, 3)` and the
player with `lumen_actor_new(scene, 42)`. Check both for `NULL`.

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
- Two actors can be linked to each other. Acquire the next actor with
  `lumen_actor_next` and release it after the update. If an actor links to
  itself, two borrows refer to the same array.
- Use the target ABI throughout. The [SDK linker details](README.md#linker-details)
  cover the PSP and N64 bridges and the separate Mega Drive module. Keep
  the C client and double arguments inside those modules. For N64 use
  the software floating-point build. For subnormal-sensitive code on
  PowerPC and ARM, preserve the [required floating-point mode](TESTING.md#subnormal-numbers).

The [record test](src/record.rs) runs such an update over 64 calls. It checks the
returned value, both fields and the lifetimes of two linked actors.
