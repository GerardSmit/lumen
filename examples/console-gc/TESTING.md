# Cross-language console tests

Use [ci.py](ci.py) to compile, link, boot and check the same suite on one or
more consoles. Use [run_tests.py](run_tests.py) to replay existing images.
Both default to all eleven targets. Missing emulators, crashes, timeouts,
unreadable results and failed cases cause a nonzero exit.

The [default suite](cases/suite.json) exercises all six VM frontends
through JavaScript, TypeScript, Lua, Luau, Python, GDScript, Pascal and
a compiled C# assembly. Each update runs with native inputs and drives
the [same two-actor scene](scene.c) for 64 frames. The host transfers its
counted root, polls the GC between calls, verifies positions and checks
that the graph dies at unload. A second update in each language modifies
the numeric fields of a managed object. Other cases cover CIL
integer wraparound, Python loops, packed values, cycle collection and repeated scene loads.

The guest includes the freestanding Lumen heap, target support code and
compiled functions. The examples keep managed state in the C and Rust
host. Arbitrary scripts that allocate their own language objects, call
built-ins, throw exceptions or import modules still require their
language runtime. See the [ownership rules](../../docs/console-gc.md#llvm-ownership-contract).

## Run locally

Run from the repository root with Python 3.10 or later. For the DS,
install the [CPU toolchain](README.md#build-and-run-the-cpu-checks),
[BlocksDS](https://blocksds.skylyrac.net/docs/setup/linux/) and the .NET
8 SDK or a compatible SDK with its targeting pack. A complete run also
needs the other [SDKs](README.md#build-console-applications) and the
[68000 tools](README.md#experimental-cpus). On Linux with SGDK set
`M68K_PREFIX=m68k-linux-gnu-` and install the cross GCC and binutils.

```sh
python -m pip install pillow==13.0.0 py-desmume==0.0.9 mss==10.1.0
python -m pip install unicorn==2.1.4 pyelftools==0.33 llvmlite==0.50.0
python -B examples/console-gc/ci.py --target-dir target/consoles --only ds
python -B examples/console-gc/run_tests.py --target-dir target/consoles --only ds
```

Omit `--only` for the whole matrix or pass several names. Use `--gc-only`
for just the built-in probes without a .NET build or an extra suite.
Use `--lumen` and `--test262-runner` to reuse host executables. To reuse
a matching set of `--client` archives and precompiled cases, run

```sh
python -B examples/console-gc/ci.py --target-dir target/consoles --from-archives --cases target/consoles/cases-1 --config drivers.json
```

## Install Nintendo tools locally

On Ubuntu 24.04 x86-64, [setup_linux.py](setup_linux.py) downloads the
pinned SDKs and emulators for GameCube, Wii, Wii U, 3DS and GBA. It
installs under a new directory and checks SHA-256 digests before using
any download. No Docker daemon, system SDK install or firmware is
required for these tests. Install the [CPU toolchain](README.md#build-and-run-the-cpu-checks),
.NET and the Python packages above. The corresponding system dependencies
are listed in the [workflow](../../.github/workflows/consoles.yml).

```sh
python3 -B examples/console-gc/setup_linux.py --out "$HOME/lumen-nintendo"
source "$HOME/lumen-nintendo/env.sh"
python3 -B examples/console-gc/ci.py --target-dir target/nintendo --only gc wii wiiu gba 3ds
```

Pass `--only gc wii` to both commands to install and boot just the
PowerPC GameCube and Wii tools. Add `--cache PATH` to the setup command
to retain the verified downloads. Each installation needs a new
`--out` location on a Linux filesystem. Source `env.sh` in each shell
that will build or run the tests.

The installer fetches just the SDK layers of [devkitPPC](https://hub.docker.com/r/devkitpro/devkitppc/tags)
and [devkitARM](https://hub.docker.com/r/devkitpro/devkitarm/tags) with
[ORAS](https://oras.land/docs/commands/oras_blob_fetch/). It extracts
[Dolphin 2609b](https://dolphin-emu.org/download/),
[Azahar 2127.1.1](https://github.com/azahar-emu/azahar/releases/tag/2127.1.1),
[Cemu 2.6](https://github.com/cemu-project/Cemu/releases/tag/v2.6)
and Ubuntu's mGBA core. To use the DS as well, install BlocksDS separately.
The DS tools have their own GCC and runtime paths. The workflow shows
the exact [pinned packages](ds-linux.sha256) for a fresh machine.

## Emulators and output

[emulators.json](emulators.json) contains launch commands and frame
limits. A `--config` JSON file overrides individual targets. Use absolute
paths. The runner creates a temporary profile per boot and removes it
after saving the guest result, logs and available diagnostic frame.
Set `LIBRETRO_DIRECTORY` for a directory of cores. Window drivers require
Linux with `xvfb-run`, Xauth, OpenGL or Vulkan support and emulators that
start the supplied image directly. A software renderer is sufficient.
On Windows use WSL for window drivers or supply a native debug-log command.

| Target | Emulator tested | Output used |
|---|---|---|
| `ds` (DS and DS Lite) | DeSmuME through py-desmume | DS memory at the link-map address, lower-screen grid fallback |
| `gba` | mGBA libretro core | Serialized state, video fallback |
| `md` | Genesis Plus GX libretro core | System RAM, with support for word-swapped data |
| `psx` | PCSX-ReARMed libretro core | System RAM |
| `gc`, `wii` | Dolphin | [OSReport](https://github.com/dolphin-emu/dolphin/blob/master/Source/Core/Core/HW/EXI/EXI_DeviceIPL.cpp) debug log |
| `wiiu` | [Cemu 2.6](https://github.com/cemu-project/Cemu/releases/tag/v2.6) | `OSReport` in the profile's `log.txt` |
| `3ds` | Azahar | [OutputDebugString](https://github.com/azahar-emu/azahar/blob/master/src/core/hle/kernel/svc.cpp) debug log |
| `psp` | PPSSPP SDL | [Guest stdout](https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceIo.cpp) in the Printf log |
| `vita` | Vita3K | Debug log, grid fallback |
| `n64` | ares v148 | Grid on isolated display |

Window drivers also read the grid if no matching log line is available.
For example, override one core or use your own command-line emulator
wrapper that writes guest log output to stdout or stderr.

```json
{
  "gba": {"core": "/opt/cores/mgba_libretro.so"},
  "gc": {"kind": "log", "command": ["/opt/console/bin/run-gc", "{image}"]}
}
```

The runner invokes arguments directly. The `{image}` placeholder must be
a separate argument. `{profile}` expands to the isolated home directory.
A driver can supply a `cwd` and a string-to-string `env` map. The profile,
XDG directories and display are reserved for isolation. When replacing the
Dolphin command, keep `-C Logger.Logs.OSREPORT=True` and
`-C Logger.Options.WriteToConsole=True` to capture libogc's `SYS_Report`.
The Azahar, PPSSPP and Cemu presets enable guest logs in the temporary profile.
Cemu uses [CoreinitLogging](https://github.com/cemu-project/Cemu/blob/v2.6/src/Cemu/Logging/CemuLogging.h#L27)
with OpenGL. The adapter saves up to 64 KiB of that log as `guest.log`.
Use `"logging": null` for another emulator that ignores these presets. Window
capture only runs on a private Xvfb display. Use only trusted emulator
binaries, game images and configuration.

The [guest](test_report.h) emits the same completion record through its
available channels. The [reader](results.py) accepts a `LUMEN1:` line
with 36 hex digits or a 14 by 14 grid with a lit border. Each inner cell
represents one bit, least-significant bit first in row order. No OCR is
needed. The [libretro adapters](emulators.py) use the
[public core interface](https://docs.libretro.com/development/cores/developing-cores/)
to read system RAM when exposed, then try a serialized state and video.

| Bytes | Meaning |
|---|---|
| 0–1 | Magic 0xA7 and version 1 |
| 2–5 | Random image ID, printed in the manifest in byte order |
| 6–7 | Case count and first failure code, zero for success |
| 8–15 | Little-endian case bitmap. Set bits mean pass. |
| 16–17 | Byte sum and one-based weighted byte sum over bytes 0–15, modulo 256 |

An image contains up to 64 results. Three slots are reserved for the
lifetime, reload and 96-actor probes. GBA and Mega Drive use a fourth slot
for a small scene. The remaining 60 slots hold language cases. The build
driver splits larger suites into batches and runs all batches. A numeric
case reports the first failing vector using a one-based index capped at
253. Code 254 is reserved for an injected test failure. A 255 indicates
an unexecuted built-in check.

Every manifest binds the image name, ID, platform, SHA-256 digest and
ordered cases. The suite identity covers the combined LLVM IR, comparison
driver, names and unsupported inventory. A run rejects mixed suites. Pass
`--cases DIR` to pin a specific prepared batch. These checks detect stale
builds and damaged reads. They do not authenticate untrusted code.

Each image keeps its own manifest. For a multi-image suite, the builder
writes an ordered index under `tests/index.json` and places the images in
`tests/batch-N/PLATFORM`. Replay reads the index automatically. Use
`--cases DIR` once for each batch, in order, to pin or relink a whole set.
The runner rejects missing, duplicate and out-of-order batches. A failed
build invalidates its old manifest.

## Add a language case

The [suite builder](cases.py) reads source paths relative to its JSON
file, invokes the shared LLVM exporter and checks the actual C signatures.
Each function entry gives a source file, exported name, input types and
result type. Separate symbols allow multiple languages to export the
same source name. Each check lists the function key, inputs and expected
result. A scene requires an `(F64, F64) -> F64` update that adds speed and
wraps once at 256. For example, alongside [advance.py](cases/advance.py)
save this as `my-suite.json`.

```json
{
  "functions": {"update": ["advance.py", "lumen_move", ["F64", "F64"], "F64"]},
  "explicit_params": ["update"],
  "cases": [
    {"name": "motion/wrap", "checks": [["update", [255.5, 2], 1.5]]},
    {"name": "motion/scene", "scene": "update"}
  ]
}
```

Use `--suite examples/console-gc/cases/my-suite.json` with `ci.py` to
replace the default language suite. Repeat the flag to combine suites.
Supported numeric types are `F64`, `F32`, `I32` and `I64`. A hexadecimal
string such as `"0x8000000000000000"` specifies an exact bit pattern.
Floating-point checks distinguish the signs of zero and accept two NaNs.
An optional fourth check field `"strict"` accepts both zero signs and
rejects NaNs. Both modes compare the actual guest results.

Only functions listed in `explicit_params` pass the declared arguments
via `--llvm-params`. Dynamic inputs can be specialized to doubles when
the frontend opts in. The compiler rejects conflicting scalar guards,
ambiguous operations, hidden receiver reads and paths that need runtime
helpers. The normal interpreter and VM JIT keep their original semantics.

## Borrow a managed record

The [guest](src/record.rs) allocates two linked objects. Each owns an
array of doubles with `speed` in slot 0 and `x` in slot 1. The source
updates `body.x` and returns the new value. The guest checks the return
value, both fields and the lifetimes of both objects over 64 calls.
Only one caller handle survives each handoff. A final collection has to
reclaim both objects. Field order deliberately differs from the Pascal
and C# declarations.

For a record case use `["record.py", "lumen_integrate", ["F64*"], "F64"]`
in `functions`, then `{"name":"motion/fields","record":"update"}` in
`cases` with `update` as the function key. The builder supplies
`--llvm-record speed,x`. The two-double pointer always comes from the
guest. Numeric vectors cannot provide pointers.

| Frontend | Accepted input in this example |
|---|---|
| [JS](cases/record.js), [TS](cases/record.ts) | Plain data fields with direct parameter bindings |
| [Lua](cases/record.lua), [Luau](cases/record.luau) | Plain table with numeric fields |
| [Python](cases/record.py) | Direct attribute reads and writes |
| [GDScript](cases/record.gd) | A static function on a plain record |
| [Pascal](cases/record.pas) | A top-level function with a `var` record parameter and `Double` fields |
| [CIL](csharp/Body.cs) | A static method with a class argument and instance fields of type `double` |

This is an explicit C binding. Supply the listed doubles in a live array
for the whole call. A language object with custom getters, overloaded
operators, descriptors, proxies or metamethods requires its runtime.
See the [export contract](../../docs/llvm.md#standalone-functions-and-cross-compilation).

To use your own field names and additional scalar parameters, follow
[Compile a game update](GAME.md). The [integration test](game/check.c)
runs all eight compiled inputs on one player, checks the result after
collecting a temporary actor and reuses the slot for a second actor.
It tests two linked actors and two arguments that alias the same actor
on every frontend. Use `--archive-dir target/consoles` to
reuse the native archives while writing another set of test images and
reports under a separate `--target-dir`.

## Test262

```sh
python -B examples/console-gc/ci.py --target-dir target/consoles --config drivers.json --test262 /path/to/test262
```

The [Test262 adapter](../../crates/test262-runner/src/console.rs) reads
the six upstream directories, including staging. It recognizes complete
files of numeric assertions. Supported cases include comparisons, signed
zeros, infinities, subnormals, NaN results and selected unary operators.
Lumen compiles the operator with two runtime operands. The guest supplies the input vectors from ROM and
compares every answer with the source expectations. A file with even one
unsupported statement is skipped as a whole. At
[revision be13516](https://github.com/tc39/test262/tree/be13516fb6441b950ba8a3df97eb34062c186972)
the adapter generated 6,814 assertions from 88 files and listed 53,487
unsupported files in `cases-1/unsupported.json`. The default suite and
these files produce two images per machine. Each machine checks 6,833
numeric results and runs 16 scenes in addition to the built-in probes.

The inputs include `Number.MIN_VALUE`. The GameCube, Wii and Wii U guests clear
[PowerPC FPSCR bit 29](https://bitsavers.computerhistory.org/components/motorola/PowerPC/2001_MPCFPE32B_PowerPC_Programming_Environments_Manual_Rev_2.pdf#page=63).
The 3DS and Vita guests clear the [VFP flush-to-zero bit](https://support.arm.com/documentation/dui0204/g/neon-and-vfp-programming/vfp---neon-system-registers/fpscr--the-floating-point-status-and-control-register?lang=en).
All restore the original state after the tests. On N64 the native module
uses [software arithmetic](README.md#experimental-cpus).

The Wii U [test and game object builder](cases.py) selects `-crbits`
to avoid a `crnand` instruction absent from [Cemu's interpreter](https://github.com/cemu-project/Cemu/blob/v2.6/src/Cafe/HW/Espresso/Interpreter/PPCInterpreterImpl.cpp#L637-L678).
Cemu 2.6 also reports [unsupported FPSCR writes](https://github.com/cemu-project/Cemu/blob/v2.6/src/Cafe/HW/Espresso/Interpreter/PPCInterpreterFPU.cpp#L502-L522).
Wii U native exports therefore call the compiler's software helpers for
scalar floating-point addition, subtraction, multiplication and division.
These calls preserve the PowerPC floating-point argument registers and
run in the guest. The SDK benchmark and shared GC archive remain unchanged.
This costs extra code and execution time. Check other floating-point
operations separately if they depend on subnormals.

This measures compiled operator behavior. A Test262 conformance run
also needs the [suite's execution modes, harness and host hooks](https://github.com/tc39/test262/blob/main/INTERPRETING.md).
To run the full hosted VM separately in the same job, include
`--hosted-test262` alongside `--test262`. By default this builds a
`fast` runner with `gc-minimal`. A supplied `--test262-runner` must support
both modes. The hosted report is in
`reports/hosted/test262-report/summary.json`. A failure, an empty run or
a file count that differs from the native adapter's inventory fails CI.
The emulator totals stay separate. The `hosted_test262` workflow input
enables this check on Ubuntu.

For a hosted-only run, inspect the totals in `test262-report/summary.json`
even if the runner exits successfully.

```sh
TEST262=/path/to/test262 cargo run --locked --profile fast -p test262-runner -- annexB built-ins harness intl402 language staging
```

To prepare on one machine and link on another, run the adapter and the
suite builder as separate steps. Transfer the resulting cases directory
without rewriting line endings. On the SDK machine, reuse the archives
with the same ABI and run `ci.py --from-archives --cases DIR`.

```sh
cargo build --locked -p test262-runner --features console
TEST262=/path/to/test262 target/debug/test262-runner --console-cases target/operators language/expressions/unsigned-right-shift
python -B examples/console-gc/cases.py --out target/operators-ds --lumen target/debug/lumen-cli --suite target/operators/suite.json --only ds
```

Use `--stage prepare` with `cases.py` for just the target-neutral IR
and C driver. On another host use `--stage emit --only md` or the desired
target list with the same `--out` directory. When calling `cases.py`
directly for a larger suite select each one-based `--shard` in turn.

## CI and diagnostics

The [console workflow](../../.github/workflows/consoles.yml) checks the
standalone heap profiles, host runner and adapter. The Ubuntu job pins
the cross toolchains and Test262 checkout. It boots both test batches,
the mixed-language game and the negative control on the DS, GameCube,
Wii, Wii U, GBA and 3DS emulators. It checks PSP, Vita, PlayStation and
N64 archives under CPU emulation. The hosted compiler is pinned
to Rust 1.98.0 for the [Unicode 17 case mapping data](https://github.com/tc39/test262/blob/be13516fb6441b950ba8a3df97eb34062c186972/test/staging/sm/String/string-upper-lower-mapping.js#L12).
Rust 1.100.1 uses Unicode 18 and disagrees with that staging fixture.
On Linux, Test262 workers limit each requested engine stack to 16 MiB and
report that size to the engine's recursion guard. The 512 MiB driver
stack is separate. Workers retire between tests if reserved address space
reaches half the 2 GiB limit. This accounts for suspended coroutine stacks that the
heap allocation counter cannot see.
The optional `all_consoles` dispatch from main uses a trusted Linux x64
runner labelled `lumen-consoles`. Configure SDK paths, `TEST262` and
`LUMEN_CONSOLE_CONFIG` on that runner. It must have all the prerequisites
listed above. No emulator or SDK is included in this repository.

The report directory defaults to `TARGET/reports`. Read `summary.json`
or import `junit.xml`. The reports include every batch. When there are
several, each run is named `batch-N/PLATFORM`. The first batch carries
one skipped group per reason and machine,
with the file count in the message. These are separate from passed cases.
Use `--fail-on-skip` when unsupported files should fail the run. Fresh
per-boot directories keep logs, records and final diagnostic frames.

Run the host tests with Python, Pillow and llvmlite. The second command
requires a built DS archive, BlocksDS and py-desmume. It boots a copy
with the first case deliberately failed and verifies the exact failure,
including its guest code. The normal images are preserved. The last
command needs matching archives, SDKs and drivers for all eleven targets.
Use `--only gc wii` or another selection to run a smaller group.

```sh
python -B -m unittest discover -s examples/console-gc -p test_runner.py
python -B examples/console-gc/negative_control.py --target-dir target/consoles
python -B examples/console-gc/negative_control.py --target-dir target/consoles --all --config drivers.json
```
