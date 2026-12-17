# Native console GC

Test a freestanding Lumen heap and a small function compiled ahead of
time. The fixture runs native code. The bytecode VM,
compiler, JIT and LLVM libraries stay on the development machine.

The [Rust binding](src/api.rs) owns a graph of actors. The [C loop](scene.c)
moves a counted root between them, calls the compiled function and polls
the GC. The [test header](console_gc.h) documents ownership. For full Luau
scripts on a hosted machine, see [the desktop test](../../docs/console-gc.md#reproduce-the-checks).
Standalone export supports scalar functions, borrowed arrays of named
doubles and [C# numeric structs](GAME.md#check-the-c-struct-abi) such as `Vector3`.
The language runtimes provide general tables, closures,
exceptions and other dynamic behavior.

See [Test compiled game updates](GAME.md) for test functions,
a generated C header and a shared actor with up to 64 numeric fields.
For a local or CI run, start with [Testing all consoles](TESTING.md).
The [shared suite](cases/suite.json) feeds the same managed scene to
JavaScript, TypeScript, Luau, Lua, Python, GDScript, Pascal and C# via CIL.
It runs in each emulator and reports individual cases as JSON and JUnit.

## Build and run the CPU checks

Use Python 3.10 or later, Rust nightly with `rust-src`, and LLVM tools
`ld.lld`, `clang` and `llvm-ar` on PATH. The console example has a separate
Cargo workspace so a hosted dependency cannot enable the interpreter.
The commands below run from the repository root. Add `.exe` to the CLI path
on Windows. Use a virtual environment for the Python dependencies.

```sh
rustup component add rust-src --toolchain nightly
python -m pip install unicorn==2.1.4 pyelftools==0.33 llvmlite==0.50.0
cargo build --locked -p lumen-cli --no-default-features --features js,py,luau,gdscript,pascal,cil,typed,llvm-control
python -B examples/console-gc/check.py --lumen target/debug/lumen-cli --client --only ds gc wii
```

Omit `--only` to test every selection in the table below. Use
`--target-dir PATH` consistently on all Python commands to change the default
`examples/console-gc/target`. Run `check.py` without arguments for just the
Rust collector with emulated platform hooks. That mode needs neither
llvmlite nor the Lumen CLI. The host unit tests also work with stable Rust.

```sh
cargo test --manifest-path examples/console-gc/Cargo.toml --locked --lib --features minimal
```

| Selection | Compiled target | Unicorn CPU model | Slab |
|---|---|---|---:|
| `gba` | ARMv4T, soft float | TI925T proxy | 8 KiB |
| `ds` | ARMv5TE, soft float | ARM946 for DS and DS Lite | 8 KiB |
| `3ds` | ARMv6K, hard float | ARM11 MPCore | 32 KiB |
| `vita` | ARMv7, hard float | Cortex-A9 | 32 KiB |
| `gc` | Big-endian PowerPC 750 | 750CXe | 32 KiB |
| `wii` | Big-endian PowerPC 750 | 750CL | 32 KiB |
| `wiiu` | Big-endian PowerPC 750 | 750CL proxy for Espresso | 32 KiB |
| `psp` | Little-endian MIPS II, O32, single float | MIPS32 proxy | 32 KiB |
| `psx` | Little-endian MIPS I, soft float | MIPS32 proxy | 8 KiB |
| `n64` | Big-endian MIPS III, N32, soft float | R4000 proxy | 8 KiB |

The [builder](check.py) emits a target-specific `move.o`, archives and
linked test ELFs in a directory per Rust target. It asks Lumen to select
the CPU and features directly. If a host LLVM installation lacks the
backend, the builder passes Lumen's target-neutral IR to llvmlite.
Set `LUMEN_LLVM_LIB` if LLVM's shared C library is outside the normal search
path. The C caller uses Clang's frontend and llvmlite for object emission.
This combination was tested with LLVM 22. Set `LUMEN_CONSOLE_RUST` to a
specific installed toolchain such as `nightly-2026-06-28` to pin the Rust build.

On PSP and PlayStation, `check.py --client` also runs [64-bit shift probes](shifts.ll)
on the MIPS CPU models. It compares all shift counts from 0 through 63 with
Python results and checks normalization by the number of leading zeros.

### Use a different source language

The [Luau](move.luau), [Lua](cases/advance.lua), [TypeScript](move.ts),
[JavaScript](cases/advance.js),
[Python](cases/advance.py), [GDScript](cases/advance.gd),
[Pascal](cases/advance.pas) and [C#](csharp/Position.cs) updates export the
same C function,
`double lumen_move(double position, double speed)`. The checks expect
position plus speed with a single wrap at 256. The CLI compiles the C#
assembly on the host. The console does not need .NET.

```sh
python -B examples/console-gc/check.py --lumen target/debug/lumen-cli --client --kernel examples/console-gc/move.ts
python -B examples/console-gc/check.py --lumen target/debug/lumen-cli --client --kernel examples/console-gc/cases/advance.py --only ds
dotnet build examples/console-gc/csharp/Scene.csproj -c Release
python -B examples/console-gc/check.py --lumen target/debug/lumen-cli --client --kernel examples/console-gc/csharp/bin/Release/net8.0/Scene.dll
```

Each invocation replaces its target's objects. Choose separate target
directories to keep more than one kernel. The Cargo feature `luau-kernel`
enables the external function call for any of the languages. The builder
passes `--llvm-params f64,f64`, checks the returned signature and links
only the function body. The compiler refuses dynamic operations that
need language helpers. The [test suite](TESTING.md) also demonstrates
`lumen_run_scene(update)` with multiple native updates in a single image.
The [record tests](TESTING.md#borrow-a-managed-record) use
`lumen_run_record(update)` to change numeric fields inside a managed object.
The [game example](GAME.md#update-two-actors-together) lends two such
arrays at once to a collision handler from any supported frontend.

## Build console applications

Run the `--client` check for the chosen platform first. For Mega Drive,
run [m68000.py](#experimental-cpus) instead. Install the matching homebrew
SDK separately. On Ubuntu x86-64 you can [install the pinned Nintendo
tools](TESTING.md#install-nintendo-tools-locally) for GameCube, Wii,
Wii U, 3DS and GBA. [sdk.py](sdk.py) uses the SDK's startup code,
system libraries, linker script and packaging tools.

| Target | SDK and environment | File under the target directory |
|---|---|---|
| `ds` | [BlocksDS](https://blocksds.skylyrac.net/docs/), `WONDERFUL_TOOLCHAIN` and optionally `BLOCKSDS` | `nds/lumen.nds` |
| `gc` | [devkitPPC and libogc](https://github.com/devkitPro/libogc), `DEVKITPRO`, `DEVKITPPC` | `gc/lumen.dol` |
| `wii` | devkitPPC and libogc with Wii controller libraries | `wii/lumen.dol` |
| `wiiu` | devkitPPC with [wut](https://github.com/devkitPro/wut) and `elf2rpl`, `WUT_ROOT` defaults to `$DEVKITPRO/wut` | `wiiu/lumen.rpx` |
| `3ds` | [devkitARM and libctru](https://github.com/devkitPro/libctru), `DEVKITPRO`, `DEVKITARM` | `3ds/lumen.3dsx` |
| `gba` | [devkitARM and libgba](https://github.com/devkitPro/libgba) | `gba/lumen.gba` |
| `psp` | [PSPDEV](https://github.com/pspdev/pspdev), `PSPDEV` | `psp/EBOOT.PBP` |
| `vita` | [VitaSDK](https://vitasdk.org/), `VITASDK` and `VITA_SAMPLES` pointing to [the samples checkout](https://github.com/vitasdk/samples) | `vita/lumen.vpk` |
| `psx` | [PSn00bSDK 0.24](https://github.com/Lameguy64/PSn00bSDK/releases/tag/v0.24), `PSN00BSDK` pointing to the SDK root | `psx/lumen.exe` (PS-X EXE) |
| `n64` | [libdragon](https://github.com/DragonMinded/libdragon), `N64_INST` with its tools and libraries | `n64/lumen.z64` |
| `md` | [SGDK 2.11](https://github.com/Stephane-D/SGDK/releases/tag/v2.11), `SGDK` pointing to the distribution, Java on PATH, `M68K_PREFIX=m68k-linux-gnu-` on Linux | `md/lumen.bin` |

For example, build and check the DS application.

```sh
python -B examples/console-gc/sdk.py ds
python -B examples/console-gc/check_sdk.py --only ds
```

[check_sdk.py](check_sdk.py) calls the entry points in each final
`lumen.elf` on a CPU model. It checks every compiled update, the pool size,
peak occupancy, completed collections and teardown. It supplies a zero
clock and skips platform startup, input and video. Run the packaged
application to test those. DS, GameCube, Wii, GBA, 3DS and PSP have
completed the benchmark in DeSmuME, Dolphin, mGBA, Azahar and PPSSPP.
PS1, N64 and Mega Drive completed it in PCSX-ReARMed, ares v148 and
Genesis Plus GX. The Vita package completed the run in Vita3K and
the Wii U RPX in Cemu 2.6.
These checks do not establish timings on a physical console.

The [benchmark](benchmark.c) runs 180 updates with 96 actors and eight
new self-cycles per update. It passes 128 units of work to the collector
and checks every position. Expect 17,280 calls, 45 completed passes and
a peak of 136 live boxes before polling. The GBA starts with 32 actors,
four cycles and 64 units of work. It should report 60 passes and a peak
of 48. Mega Drive starts with four actors, one cycle and 16 units.
It should report 90 passes and a peak of six. Use A for the smaller
run or B for the shared stress test on these two platforms.

PS1, N64 and Wii U run once and leave the results on screen. On the other
platforms A or Cross repeats, and START or the Wii HOME button exits.
The DS plots live object counts on the second display. PS1 reports
scanlines measured by counter 1. Mega Drive reports approximate SGDK
subticks (76,800 per second). The 96-actor stress case can take over
30 seconds on the 68000.

The timer covers game logic and GC. Step and finishing-step maxima are
separate. Finishing a pass and unloading the scene are synchronous.
A 60 Hz game needs to fit rendering, sound and the rest of the frame into
the remaining time. Record results on the actual device with game assets
loaded before choosing limits.

### Linker details

- GameCube, Wii and Wii U use the same [PowerPC archive](powerpc750-none-eabi.json)
  with different startup files. Keep SDK libc ahead of weak freestanding
  memory helpers. On GBA the SDK's libgcc divmod routines must also win.
- Wii U uses `-msdata=none` and `wut.specs`. Keep `lumen.elf` for CPU
  checks. The converter reads a copy without the `.note.GNU-stack`
  section. For floating-point behavior on Cemu see [Test262](TESTING.md#test262).
- PSP's SDK uses EABI. LLVM emits a self-contained [O32 module](mipsel-sony-psp.json).
  The [assembly bridge](psp_bridge.S) supplies the argument area and saves
  the global pointer. The SDK build checks for unresolved references before
  joining the two modules and exporting only three integer entry points.
  Keep double-precision operations inside O32. A PSPSDK EABI caller cannot
  link the O32 actor API directly.
- The PSP, Vita and Wii U loaders can move the data segment. Their example builds
  use `LUMEN_RELOCATABLE` to align the slab at runtime and reserve 32 KiB
  of extra padding. This makes their static pool 69,644 bytes. Other
  targets require the linker and loader to preserve the slab alignment.
- The Vita demo uses `LUMG00001` as its sample title ID. Change it in
  [sdk.py](sdk.py) for another application.
- [PS1](mipsel-sony-psx.json) uses O32 with software floating point and
  `-mno-abicalls`. The build passes only initialized load segments to
  [elf2x](https://github.com/Lameguy64/PSn00bSDK/blob/v0.24/tools/util/elf2x.c).
  Otherwise version 0.24 includes the address-zero GNU stack marker in the
  memory range. The resulting `.exe` runs on a PlayStation.
- [N64](n64_bridge.S) keeps the N32 module separate from libdragon O64.
  C, Rust and compiled functions use software floating point. A real
  [VR4300](https://n64dev.org/p/U10504EJ7V0UMJ1.pdf#page=243) can trap on
  subnormal inputs. The SDK build checks the module's floating-point ABI.
  Do not let LLVM use the global pointer as a temporary. The SDK's
  [interrupt handler](https://github.com/DragonMinded/libdragon/blob/trunk/src/inthandler.S)
  needs it even during a GC poll. The build rejects such use. Preserve
  `-mno-abicalls` on Clang inputs as well as on the target machine.
- SGDK uses its own memory APIs. [sdk.py](sdk.py) resolves and hides the
  LLVM module's memory helpers before linking. The 68000 medium code
  model supports references between cartridge ROM and distant work RAM.

## What the library tests cover

1. [probe.elf](src/lib.rs) builds a ring of 256 entities in one chunk and
   frees a 256-object chain. A counted raw handle spans GC polls. An
   8-byte packed slot is the only external root during a full collection.
   Checks cover 1,026 native calls with the external kernel, signed zero,
   NaN, both boolean offsets, handle round trips, and weak handles that
   outlive the heap.
2. With `--client`, [scene.elf](scene.c) runs the C example for 64 updates.
   The host transfers its only external root before releasing the previous
   owner. The scene refuses early close while that root is live.
3. `arena.elf` links solely from the combined `liblumen_scene.a`. It calls
   the actual [arena allocator](arena.c) and loads and unloads the scene
   twice. No emulated host callbacks or dynamic imports are permitted.

The first two runs allow a single aligned slab and 4 KiB of other storage,
including the 1 KiB collector workspace. They verify every free against
the allocation layout and reject new temporary allocations after startup.
The harness then refuses each allocation in turn. It tests the workspace,
counter, drop queue, boxed state, chunk directory and first slab in both
runs, plus a seventh slab reacquisition in the Rust run. The third run
uses 12 KiB or 36 KiB of fixed storage plus 12 bytes of bookkeeping.
See [measurements and exclusions](../../docs/console-gc.md#reproduce-the-checks).

## Embed in a C or C++ game

Include [console_gc.h](console_gc.h). Link the application before
`liblumen_scene.a` with the SDK's startup code, matching calling convention
and linker script. Call `lumen_arena_example()` after BSS initialization.
Zero means success. Enable section garbage collection where supported.
For a custom allocator or game loop, use `scene.o`, `arena.o`, `move.o`
and `release/liblumen_console_gc.a` as individual components in place of
the combined archive, replacing the appropriate components.

- `lumen_scene_open(max_actors, max_chunks)` fixes the handle workspace and
  slab allowance. The sample reserves 256 actors and one chunk.
- Use `lumen_scene_open_fields(max_actors, max_chunks, LUMEN_FIELD_COUNT)`
  with [generated code](GAME.md#own-the-actor). Borrow the inline array
  with `lumen_actor_fields` while the caller owns the actor.
- A successful `lumen_actor_new` or `lumen_actor_next` returns one owner.
  Retain for every additional owner. Release once per owner, including
  temporary results. `lumen_actor_link` borrows both arguments and installs
  a counted field. It rejects objects from another scene.
- Poll between mutations with `lumen_scene_step`. Call
  `lumen_scene_collect` before a retry under pressure. Release all roots
  before `lumen_scene_close`. If it returns zero, the scene remains usable.
- Compile `arena.c` with `-DLUMEN_SLAB_BYTES=8192` or `32768` to match
  the archive. The default allocator provides one slab and 4 KiB of bump
  storage. It resets after the final free. Use a custom allocator for
  concurrent scenes or arbitrary payload buffers. Replace `console_panic`
  with the SDK's fatal-error routine.
- The Python builds enable `fallible-init` on nightly. This makes the
  setup allocations recoverable. A stable build using `Heap::new` and
  `Box::new` needs guaranteed startup memory.

To build only the Rust library for a custom DS host, run the following.

```sh
cargo +nightly build --manifest-path examples/console-gc/Cargo.toml --locked --release --target armv5te-none-eabi --features minimal,fallible-init -Z build-std=core,alloc,compiler_builtins -Z build-std-features=compiler-builtins-mem
```

Supply the allocator and panic hooks before calling `lumen_gc_probe()`.
Codes 1 and 2 indicate setup or slab failure, 3 and 5 indicate collection
failure, 4 and 6 indicate wrong liveness or arithmetic, 7 indicates
teardown failure and 8 indicates a layout failure.

## Experimental CPUs

Rust's [PlayStation 1 target](https://doc.rust-lang.org/rustc/platform-support/mipsel-sony-psx.html)
uses experimental MIPS I code generation. Generic MIPS32 emulation cannot
validate original load delays. The Rust target and isolated LLVM emitter
disable delay-slot filling for MIPS I. The fixture checks the emitted
instructions for loads in branch delay slots before linking. A load in
a call's delay slot once left a stale double in the PSX comparison helper.
The [N64 target](mips3-none-n32.json)
uses MIPS III and 32-bit pointers, following
[libdragon-rs](https://github.com/sarchar/libdragon-rs/blob/main/mips-nintendo64-none.json).
It requires a matching N32 soft-float caller. The standard [libdragon makefile](https://github.com/DragonMinded/libdragon/blob/trunk/n64.mk)
uses O64. Compile your own actor calls into the N32 module, with a matching
SDK-facing wrapper for any new entry point. The target-neutral C ABI
needs one more step before N32 object emission. A 32-bit argument or
result occupies a sign-extended 64-bit register, even for an unsigned
word. The [fixture emitter](console_targets.py) applies this rule to
calls and signatures. A captured variable uses a high-bit shape ID so
a caller passing the wrong upper bits fails the record access check.

The [M68000 test](m68000.py) is separate. Use nightly-2026-12-16 with
`rust-src`, an LLVM 24 snapshot with the M68k backend (`llc-24` and
`clang-24`, with `llvm-dis` beside the resolved `llc` binary), and GNU
M68k binutils including `ld`, `ar` and `objdump`. The script exports Rust
IR, disables long tail branches and skips the MOVEM combining pass.
It expands checked 32-bit multiplication through the existing 64-bit
compiler builtin. It widens positive address-register constants that
MOVEA.W would sign-extend and checks for 68020-only long multiplication
and division. It supplies a bytewise [memory helper](memory.c) and runs
the same three ELF tests with the
M68000 CPU model. To package the [Mega Drive / Genesis application](md.c),
follow with the SGDK step on Windows.

```sh
python -B examples/console-gc/m68000.py --lumen target/debug/lumen-cli
python -B examples/console-gc/sdk.py md
python -B examples/console-gc/check_sdk.py --only md
```

The same `--kernel` option works here. If the tools are on different
systems, run `--stage prepare` with the Rust toolchain and Lumen CLI,
`--stage link` with the cross tools and `--stage check` with the Python
dependencies. Share the target directory between the three steps.
