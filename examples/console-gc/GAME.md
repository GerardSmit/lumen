# Test compiled game updates

These fixtures check native calls, data layout and GC ownership with a
small test host. The manifests, actor functions and generated headers
belong to the test harness. They define no public game API. See the
[ownership boundaries](../../docs/portable-runtime.md#ownership).

[drive.js](game/drive.js) moves a player, limits its position and reverses
its velocity on impact. [damp.py](game/damp.py) changes its velocity. Both
functions work on the same actor. [check.c](game/check.c) keeps one player
alive while a temporary actor is collected. TypeScript, Lua, Luau,
GDScript, Pascal and C# then advance the player in turn. Finally, all
eight inputs simulate a collision between the player and a second actor.
The actors exchange velocities and move for the rest of the frame.

The fixture specifies the field order in [game.json](game/game.json).
Lumen compiles the functions to a single native object for each selected
target. The generated `game.h` declares their C signatures and names
the fields. The probe links the target object to the test bindings.
All compilation happens on the development machine.

## Build the example

Use the [build prerequisites](README.md#build-and-run-the-cpu-checks).
Run from the repository root. Add `.exe` to the Lumen CLI path on Windows.
This example needs .NET 8 or later on the build machine to produce the CIL
input. A smaller fixture can omit that input.

```sh
dotnet build examples/console-gc/csharp/Scene.csproj -c Release -m:2
python -B examples/console-gc/library.py --lumen target/debug/lumen-cli \
  --out target/game/exports --only ds gc wii
```

The result is a shared `target/game/exports/game.h` and, for example,
`target/game/exports/gc/game.o`. The client includes the generated header
and [console_gc.h](console_gc.h). It links against `game.o` and the test
archive `liblumen_scene.a` built with `check.py --client`. A standalone
math check can instead pass an ordinary C array of the declared length.

## Check the C# struct ABI

[Physics.cs](csharp/Physics.cs) updates a position and velocity, resolves a
floor collision and returns a prediction by value. The private integration
helper deliberately keeps its call boundary. The actor owns the eight
`float` values of `BodyState`, including a floor and a restitution factor.
No managed reference is stored in this payload.

After building Scene.dll above, run the following from the repository root.

```sh
python -B examples/console-gc/library.py --lumen target/debug/lumen-cli \
  --manifest examples/console-gc/game/vectors.json --test examples/console-gc/game/vectors.c \
  --out target/game/vectors --only ds 3ds
python -B examples/console-gc/check.py --target-dir target/game/probes \
  --game target/game/vectors --only ds 3ds
```

The second command uses the [CPU model prerequisites](README.md) and needs
no console SDK. It verifies the client and game object digests, links them
with the target GC and runs the client on ARM946E-S and ARM11. Expect 67
game calls per CPU, including the prediction and a zero-step update.

The [manifest](game/vectors.json) uses `const {F32,F32,F32}*` for each
copied vector and a final `out {F32,F32,F32}*` with a `void` return for
the prediction. Mutable references such as the body passed to `tick` use
a bare `{...}*`. A uniform layout produces a typed C pointer. A mixed layout
produces `void *` with a layout comment in the generated header.

[The C client](game/vectors.c) uses `lumen_scene_open_bytes` to reserve
32 bytes per actor and `lumen_actor_storage` to borrow exactly that size.
The fixture accepts 1 to 512 bytes and provides eight-byte alignment. Keep the
actor rooted across the call and take a fresh borrow after every collection
step. The client writes the prediction in place, drops an actor cycle and
runs another 128 steps across 64 frames. Follow the [console test
instructions](#run-the-game-as-a-console-test) with the vector output directory
and rebuild the scene archives when changing the C API.

## Define a test case

Start with a JSON file in the same folder as the source files. A smaller
version of the example uses just two functions.

```json
{
  "record_fields": ["limit", "speed", "x"],
  "explicit_params": ["drive", "damp"],
  "functions": {
    "drive": ["drive.js", "drive", ["F64*", "F64", "F64"], "F64"],
    "damp": ["damp.py", "damp", ["F64*", "F64"], "F64"]
  }
}
```

Pass its path to `library.py --manifest PATH`. Each entry gives the source
path relative to the manifest, the source function, the argument list and
the result. The key becomes the suffix of `lumen_game_` in C. The builder
checks the C signature reported by Lumen and the type in the emitted LLVM
module before combining functions.

| Manifest item | Meaning |
|---|---|
| `F64`, `F32`, `I32`, `I64` | C `double`, `float`, `int` and `long long` on the supported targets |
| `F64*` | Zero or more leading inputs. Each borrows an array of writable doubles, one per named field |
| `record_fields` | Between 1 and 64 distinct ASCII identifiers in array order. Omit for scalar functions |
| `explicit_params` | Names of exports whose numeric arguments should be bound with `--llvm-params`. Use `F64` for untyped numeric inputs in JS, Python and Lua or Luau |

An export can use a subset of the fields. Every export in one manifest
shares the same order. Changing the order requires rebuilding the C
client and all dependent game objects together. The runtime checks the
field count and owner. It cannot infer names or detect reordered fields.
Keep the generated header, objects and `library.json` together.

The exporter accepts standalone operations and direct, plain numeric
fields. A plain record has no accessors, custom dispatch, proxies,
metamethods or hidden references. Operations that require a language
runtime still need a hosted VM. See the [frontend examples](TESTING.md#borrow-a-managed-record).
Do not pass a pointer to a VM object as a `double *`.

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

The builder supplies `--llvm-record limit,speed,x --llvm-record-count 2`
and `--llvm-params f64`. Both pointers use the same field order. Acquire
an owned reference to the next actor before accessing its fields.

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
For Pascal, use `var` parameters of the same record type. For CIL, use
the same class for both arguments.

## Run the game as a console test

Add `--test` with a freestanding C file defining
`unsigned lumen_check_game(void)`. Return zero on success or 1–253 for a
specific failure. The harness compiles it as a separate `driver.o` and
adds `game/integration` to the built-in lifetime checks. The example
[client](game/check.c) checks all sixteen exports of the default manifest.
Codes 10–17 identify two-actor failures in handler order. Codes 20–27
identify failures when both parameters refer to the same actor.

```sh
python -B examples/console-gc/library.py --lumen target/debug/lumen-cli \
  --out target/game/exports --test examples/console-gc/game/check.c --only ds gc wii
python -B examples/console-gc/ci.py --target-dir target/game --only ds gc wii \
  --archive-dir target/consoles --cases target/game/exports
```

Use `--archive-dir` for a prior `ci.py` or `check.py --client` build.
Omit it and pass `--lumen target/debug/lumen-cli` to build fresh archives.
Use `--config drivers.json` for [local emulator paths](TESTING.md).
Read `target/game/reports/summary.json` or `junit.xml`. A normal
`library.py` build without `--test` leaves the test client out.

For a split build, run `library.py --stage prepare` with the compiler,
manifest and optional test client. Copy the output directory without
changing line endings. On the SDK machine, run `library.py --stage emit`
with the same `--out` directory and the required `--only` targets. The
script checks the input digests before emitting objects.
