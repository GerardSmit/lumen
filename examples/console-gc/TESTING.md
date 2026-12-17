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

The same installer accepts one additional platform per installation
with `--only psp`, `--only vita`, `--only psx`, `--only n64` or `--only md`.
Use the platform-specific host dependencies from the workflow. The first
N64 installation builds ares from source and caches the executable and
resources, so use a trusted cache directory. For Vita3K use Ubuntu 26.04.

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

[targets.json](targets.json) contains launch commands and frame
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
| `psp` | PPSSPP SDL (PSP-1000) | [Guest stdout](https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceIo.cpp) in the Printf log |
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
The target machine gets the selected test features for both halves of
the fixture. The object emitter also rejects that opcode in executable
sections before the guest can hang.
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

## Build measurements

After running the CPU probes, language cases, game and feature jobs in
the [workflow](../../.github/workflows/consoles.yml), collect one report
per platform. Use a fresh target directory for the second build and
keep the same SDK, CLI and input suites for both runs.

```sh
python -B examples/console-gc/baseline.py --root target --only ds \
  --lumen target/bin/lumen-cli --suites consoles game features
python -B examples/console-gc/baseline.py --root second --only ds \
  --lumen target/bin/lumen-cli --suites consoles game features \
  --compare target/baseline/ds.json
```

Omit `--suites` to compare just the feature images and CPU probes.
With both `calls` and `managed`, the measurements also compare the
direct add in the multi-export object against the scalar-only control.
The check uses pre-link instruction bytes and software floating-point
relocations so final addresses cannot mask a change in generated code.
The JSON in `baseline/` includes allocated ELF sections, map and image
hashes, the guest verdict for each case, compiler versions, hosted LLVM
counters and the separate CPU probes. The comparison fails on changes
to inventory, probe measurements or section totals. It ignores per-run
identifiers, packaging and emulator time. Inspect the link maps and
tool versions before accepting a size change. A sentinel measures bytes
touched by the probe on its stack. Peak allocation requests exclude
allocator overhead and do not measure the full SDK process.

## Freestanding ABI and trap test

Use the same host toolchain, LLVM and emulator dependencies as the
language jobs. After building a platform's archives, run the contract
test with the SDK environment active.

```sh
cargo build --locked -p lumen-codegen --example console_contract
python -B examples/console-gc/contract.py --only ds \
  --compiler target/debug/examples/console_contract --out target/contract/exports
python -B examples/console-gc/ci.py --target-dir target/contract --only ds \
  --archive-dir target/consoles --cases target/contract/exports
```

The generated module uses the same shared IR and LLVM backend as game
exports. It sends a pointer through C and back, reads the address of a
named C object, calls a helper with a context, handle, index and output
pointer, and checks both status paths. The four-byte aligned field test
uses an eight-byte base plus a four-byte offset. On DS, the job also checks
the instructions in `fields.s`. Per-object symbol allowlists catch missing
runtime dependencies and unintended unwind references.

The host uses Clang and its native C library as a reference. Game object
math calls are renamed by `llvm-objcopy` to resolve against the Rust
archive's private libm functions. These vectors compare the square root,
signed zero, floor, ties-to-even, modulus and integral power exactly. The
absolute tolerance for sine and cosine at the sampled inputs is 1e-14.
This test provides no guarantee about other inputs or accuracy on hardware.

The last function intentionally traps. The Rust handler records the code
and calls the adapter's non-returning reporter. A test image that expects
a trap uses record version 2 with 32 verdict bits and a big-endian trap
code in bytes 12 through 15. A return, wrong code or inconsistent bitmap
cannot pass. Normal version 1 reports keep all 64 verdict bits. Add
`contract` to the baseline suites to preserve the code and section sizes.

### Target settings

[targets.json](targets.json) holds every platform's LLVM settings, slab
size, C flags, bridge, image and emulator. The four custom Rust target
files supply additional rustc constraints and are checked against the
catalog before a build. Use `--backend llvm --llvm-function NAME
--llvm-console ds` for direct emission or `--llvm-console portable --emit
llvm-bc` for the neutral handoff. This option requires caller-provided
record and kernel buffers to start at a four-byte aligned address. Plain
hosted and generic pointer parameters retain their original contracts.

The scripts link bitcode, set the target layout and run target optimization
before emitting objects. Text listings are for inspection. Mega Drive
uses the pinned LLVM 24 snapshot for rustc bitcode and the game. Keep
the MOVEM workaround in place when changing the toolchain. The N64 ABI
requires software floating point and reserves the global pointer across
interrupts. The Wii U driver selects the common 750 ISA for CPU tests
and replaces affected floating point operations for Cemu.

## Standalone AOT feature probes

The [feature runner](features.py) tries each source example separately
with the standalone LLVM exporter. [Script fixtures](feature_sources.py)
cover seven inputs. [C# fixtures](features/Probes.cs) are compiled to IL
before export. Install .NET 8 targeting packs and the .NET 11 runtime
for CoreLib resolution. Use the same CLI and console archives as the
language tests. For example, after a DS run use

```sh
python -B examples/console-gc/features.py --lumen target/bin/lumen-cli \
  --archive-dir target/consoles --target-dir target/features --only ds
```

The workflow has eight language preparation jobs and eleven SDK and
emulator jobs, each matrix with fail-fast disabled. Each language job
builds its scalar and managed bitcode and runs its hosted references,
suspension traces and rejection tests once. It also prepares any
[assigned original programs](conformance/README.md). The emulator jobs
verify the build ID, source, ABI, oracle and bitcode before linking
the shared inputs. Native objects and guest results belong to the
platform run. Each platform gets its own SDK and emulator cache.

Missing or invalid inputs produce errors for the affected language.
The other programs can still boot. Incomplete managed groups omit the
cross-language controls, return an error and cannot qualify for device
validation. `exports/errors.json` reports missing artifacts and failed
controls. `exports/features.json` reports the individual programs.
Larger groups use multiple images with room for four GC controls each.

To prepare Python scalar and storage inputs without an SDK, then
consume the artifacts from all eight language jobs on one machine, use

```sh
python -B examples/console-gc/features.py --language python --build "$GITHUB_SHA" \
  --lumen target/bin/lumen-cli --target-dir target/languages/features/python
python -B examples/console-gc/storage.py --language python --build "$GITHUB_SHA" \
  --lumen target/bin/lumen-cli --sources target/languages/features/python/sources \
  --out target/languages/storage/python
python -B examples/console-gc/features.py --prepared target/languages/features --build "$GITHUB_SHA" \
  --archive-dir target/consoles --target-dir target/features --only ds
python -B examples/console-gc/storage.py --prepared target/languages --build "$GITHUB_SHA" \
  --archive-dir target/consoles --out target/storage/exports --only ds
```

The same two steps apply to `storage.py --calls` and `suspension.py`,
using folders `calls` and `suspension`. The combined local `--lumen`
commands below also support compiling and linking on one machine.

The numeric, language semantics and runtime integration tables show
the outcome of each concrete example. Numeric, storage and call exports
each run four pairs of inputs on the guest. Suspension tests check event
order. The table also includes the
existing managed scene and record checks from the regular language
suite. The host owns the objects in those two checks. A successful record
update says nothing about whether a script can allocate its own object.

| Mark | Meaning |
|---|---|
| OK | The guest reported a passing case. |
| M | The scalar compiler refused this case and the guest passed its managed export. |
| FAIL | The guest returned a wrong result. |
| U | The compiler rejected this standalone example before any guest ran it. |
| ERR | An unexpected compiler error or regression occurred. |
| — | No example was supplied or there was no guest verdict. Check the stage outcomes. |

Read `features/features.json` in the platform artifact for the compiler
diagnostic and `features/reports/summary.json` for guest outcomes.
Recognized limitations are reported without blocking other probes.
Compiler crashes, unexpected diagnostics and rejected baseline exports
fail the job. Promote newly supported probes in the corresponding
[language plan](conformance/README.md). Hosted execution can use runtime
services and fall back to bytecode. These tables only describe the
[standalone ABI](../../docs/llvm.md).

### Language coverage

`suite_inventory.py` checks the pinned test identities, source revisions
and local fixtures. `conformance.py` checks every language plan against
its source inventory. Run both before changing a plan. The workflow
checks external Git trees in a separate cache and tests each platform in
its own job. The summary job combines the guest results in `coverage.json`
and lists the bytes occupied by individual entry points. A folded
function may share storage with another symbol. Do not sum those rows
to estimate the size of the VM.

The [plan format and commands](conformance/README.md) distinguish
example results, numeric projections and original reference tests. A
missing result for any required assignment fails the normal gate. Pending
tests still block the optional `--release` gate even when CI is green.

## Standalone programs

Use `compile --backend llvm --llvm-exports MODULE.json` for several C
exports in one invocation. Relative sources resolve from the input file.
For example, save this file next to [counter.js](interop/counter.js).

```json
{
  "version": 1,
  "start": "counter_start",
  "imports": [
    {"binding": "nativeSum", "symbol": "host_sum", "params": ["f64", "f64"], "result": "f64", "nounwind": true},
    {"binding": "nativeBytes", "symbol": "host_bytes", "params": ["bytes"], "result": "u32", "nounwind": true}
  ],
  "exports": [
    {"source": "counter.js", "entry": "add", "symbol": "counter_add", "params": ["f64"], "closed": true},
    {"source": "counter.js", "entry": "read", "symbol": "counter_read", "params": ["f64"], "closed": true}
  ]
}
```

```sh
lumen-cli compile --backend llvm --llvm-exports module.json --llvm-console portable \
  --emit llvm-bc --llvm-opt size -o module.bc
```

The `module.bc.json` report lists entry signatures, live imports, the
LLVM producer and the frame bound for closed numeric calls. Set `depth`
on a recursive export. Call the reported start function exactly as
`uint32_t counter_start(void)` and check for zero before using exports.
The [fixture](interop.py) compares state, failure and retry with hosted
programs. It links several independent programs into one test executable.
The JS graph checks dependency order, live imports, cycles and failures.
CIL static fields share one lazy guard per type. Precise constructors run
before the method body. A `beforefieldinit` method that never touches
a field can run without the guard. Guarded methods return a status and
write their last argument only on success.

The caller supplies each `bytes` argument as a borrowed `const uint8_t *`
and a `uint32_t` length. The probe includes an empty range and an embedded
zero followed by a multibyte character. It calls the SDK's string length
function only on a local, terminated copy. The failure control
returns a wrong length on the final call. Only `sdk/borrowed-bytes`
should then fail. Neither callback nor import owns the borrowed data.
Do not poll the collector from an interrupt or retain the pointer.

```sh
python -B examples/console-gc/numeric_reference.py --lumen target/bin/lumen-cli --out target/reference
python -B examples/console-gc/interop.py --lumen target/bin/lumen-cli --out target/interop/exports --only ds
python -B examples/console-gc/ci.py --target-dir target/interop --archive-dir target/consoles \
  --cases target/interop/exports --only ds
python -B examples/console-gc/negative_control.py --target-dir target/consoles \
  --interop target/interop/exports --only ds
```

The [source probe](source_trap.py) generates `depth_probe` with a depth
limit of eight and forces a trap. The guest publishes the trap code (T),
build ID (I), program counter (P), return address (R), runtime anchor
address (B) and relative offset (D). Its compact machine-readable report
includes a signed 24-bit displacement, a 32-bit trap code and a per-link
32-bit test ID. Keep the unstripped ELF with the image and manifest.
The ID identifies the matching link. The manifest also checks the
image SHA-256 digest. Substitute the guest's hexadecimal addresses and
ID in the following command.

```sh
python -B examples/console-gc/symbolize.py target/trap/tests/ds/lumen.elf \
  --id "$ID" --anchor depth_probe --base "$BASE" --pc "$PC" --trap-label
```

Each emitted test object has a `.link.json` report with actual ELF
imports, function sizes and static references to software double helpers.
The counts describe relocation sites. They do not measure execution time.

## Managed array experiment

Build the CLI with `llvm-managed` and `cil`. The console archive needs
`--managed` for these probes. The private ABI is for compiler and runtime
testing. The only array type accepted in this experiment is a fixed CIL
`System.Double[]`. A status of zero makes the output valid. On failure
the caller can take the pending error and the previous output is untouched.

Use the same `Probes.dll` as the [feature run](#standalone-aot-feature-probes).
The following commands assume the DS and GameCube tools are installed.
Select a single platform in each command when testing one SDK at a time.

```sh
python -B examples/console-gc/check.py --lumen target/bin/lumen-cli --client --managed \
  --target-dir target/consoles --only ds gc
python -B examples/console-gc/managed.py --lumen target/bin/lumen-cli \
  --assembly target/features/sources/dotnet/bin/Probes/release/Probes.dll \
  --archive-dir target/consoles --out target/managed/exports --only ds gc
python -B examples/console-gc/ci.py --target-dir target/managed --archive-dir target/consoles \
  --cases target/managed/exports/none --cases target/managed/exports/size --only ds gc
```

[The CPU controls](managed.py) compare scalar and managed ELFs, maps,
helper call order and allocation peaks. They repeat the managed call with
each allocation refused in turn. Each `measurement.json` stores five
host timings under Unicorn. Device timing requires a physical console.
[The SDK tests](managed/driver.c) exercise collection while an owner is
live, rejection after a partial write, both index bounds, a zero-length
array, one-object budget exhaustion and recovery. Each optimization
level boots separately. Check the guest report as well as the CPU controls.

## Bounded storage fixtures

Build the selected frontends with `llvm-number-map,llvm-linq`. Both
include `llvm-managed`. Run the suite with `--storage --number-map --array-sum`
to include the array, record, text, table and observation services in the
test archive. The numeric keys can be omitted from archives used for
other suites. This also works on the separate 68000 build.
Run `features.py` first. Its source files and
managed assembly are the inputs for both the hosted and native comparisons.

```sh
python -B examples/console-gc/numeric_reference.py --lumen target/bin/lumen-cli \
  --assembly target/features/sources/dotnet/bin/Probes/release/Probes.dll --out target/reference
python -B examples/console-gc/storage.py --lumen target/bin/lumen-cli \
  --sources target/features/sources --out target/storage/exports --only ds
python -B examples/console-gc/ci.py --target-dir target/storage --archive-dir target/consoles \
  --cases target/storage/exports --only ds
```

The [storage runner](storage.py) compiles each selected export separately
so a failed frontend leaves the other diagnostics available. It checks the
exact helper imports before linking the accepted functions. The hosted
comparison and guest driver check the same four input pairs against the
same expected values. The workflow retains `storage/exports/features.json`,
per-entry bitcode and declarations, the native link map and the guest
verdict. A missing result remains untested. The managed stage fails when
a required export regresses.

The JavaScript, TypeScript and C# collection cases test replacement,
membership, count and numeric retrieval. The set probes add repeated
zero signs and NaNs. A direct C control checks missing reads, out-of-space
writes, equality across NaN payloads, and handle type errors. Rejection
witnesses cover unknown keys in JavaScript, wrong methods, custom
constructors and unproved key types.

The C# `List<double>` fixture reads the count before and after an alias
adds an item, then replaces an element through the indexer. LINQ cases
check empty sums, a mean before list growth, and enumeration order when
a large magnitude would absorb a small addend. Reading a reserved slot
before insertion and averaging an empty list must fail compilation.

The Unicode cases distinguish byte length (Lua and Luau), code points
(Python and GDScript) and UTF-16 code units (JavaScript, TypeScript,
Pascal and C#). Inputs cover an empty string, a supplementary character
and an accented character. C# also includes an embedded zero. The
compiler must reject an unpaired C# surrogate for this storage profile,
a user-defined `get_Length`, a shadowed Python `len` and a numeric
argument passed to it.

The direct C tests exercise seven additional behaviors, including a detached
cycle, replacement at table capacity, invalid UTF-8 and bounds failures.
Every test opens and closes its own context so a one-slab arena can be
reused across different size classes. The fixtures do not require a game
runtime. Their private ABI is subject to change.

## Original script exports

The optional `llvm-script` profile accepts `script` set to `"default"`
or `"strict"` on a closed, zero-parameter JS or TS entry in an
`--llvm-exports` file. A native binding can be an identifier or a
namespace member. For example, `assert.sameValue` takes two doubles.
The entry returns zero after every statement has completed. See the
[original script runner](conformance/README.md#run-the-assigned-original-scripts)
for the source pins, controls and evidence requirements.

### Closed numeric built-ins

Add `llvm-builtins` to the host CLI alongside the selected language
features. Pass `--ecma-math` when building the console test archives
for the full feature and original-script jobs. A numeric-only host that
does not use the ECMAScript helpers can keep that archive option off.

The compiler first resolves a language binding. A call to a user
function named `ceil` does not qualify as a call to a built-in. The
F64 profile covers selected direct Math operations in JS and TS,
immutable Lua and Luau imports, GDScript utilities, Pascal native
descriptors and absolute Python imports from the built-in `math`
module. An alias such as `from math import atan2 as angle` works.
A shadowed import or a Python function that may require an exception
edge, such as a general `sqrt`, fails closed.

Use `llvm-script` for script entries. An import can accept one or more
exact doubles followed by `"bytes?"`, with result `"u32"` and
`"nounwind": true`. The last argument must be a string literal or
absent. The host receives a borrowed byte pointer and a 32-bit count.
The omitted argument supplies an empty range. No callback, collection
or pointer retention is allowed during the borrow. For example, the
assertion adapter receives its optional diagnostic this way.

```json
{
  "binding": "assert.sameValue",
  "symbol": "reference_same_value",
  "params": ["f64", "f64", "bytes?"],
  "result": "u32",
  "nounwind": true
}
```

The guest controls distinguish signed zeros, compare NaNs, detect a
failure in the second assertion and check the exact message bytes,
including an embedded zero and a multibyte character. The scripts use
the same read-only constants as the hosted Math and Number objects.

### Signed integer output

`llvm-output` accepts a named `output` import on a closed GDScript
or CIL procedure with no arguments. Declare exactly one `i64` for
GDScript `print` or `i32` for C# `Console.WriteLine`, result `void`,
and `nounwind` true. Selecting an import affects just that export.
The host supplies the output policy. For example, an unshadowed
GDScript print on a stateless class uses this program file.

```json
{
  "version": 1,
  "imports": [{"binding":"line","symbol":"emit_line","params":["i64"],"result":"void","nounwind":true}],
  "exports": [{"source":"counter.gd","entry":"test","symbol":"count","closed":true,"output":"line"}]
}
```

`llvm-fnptr` separately enables exact static managed function pointers
over signed 32-bit integer lanes. A signature cast cannot change arity
or width. Neither flag requires target-side heap support. The test
fixture adds `--integer-output` to the archive builder for decimal text.

### Closed script output and exit status

Select `py,llvm-stream` in the CLI for a closed Python module. It
compiles `main` to a no-argument C function returning `int32_t`. The
module resolves the names under `stream` to imports. Only `out` is
mandatory. `err` receives a terminal diagnostic and `integer` receives
signed values for decimal display without a trailing newline. The
frontend emits separators and line endings. The host may neither retain
the borrowed UTF-8 bytes nor call back into Lumen during the borrow.
The byte count includes any embedded zero.

```json
{
  "version": 1,
  "imports": [
    {"binding":"text","symbol":"write_bytes","params":["bytes"],"result":"void","nounwind":true},
    {"binding":"error","symbol":"write_error","params":["bytes"],"result":"void","nounwind":true},
    {"binding":"decimal","symbol":"write_int","params":["i64"],"result":"void","nounwind":true}
  ],
  "exports": [{"source":"script.py","entry":"main","symbol":"start","closed":true,
               "stream":{"out":"text","err":"error","integer":"decimal"}}]
}
```

The Python frontend uses its constant folder for fixed operands.
It can specialize indexing into an unmodified literal sequence, length,
ASCII decimal conversion and simple parameterless procedures. It
preserves argument evaluation before output, unconditional `finally`,
`ValueError`, `IndexError` and `sys.exit`. Mutable or shadowed bindings,
dynamic calls and unproved imports require other support. Constant
folding does not exercise a dynamic list, a target decimal parser or
a general exception unwinder. The diagnostic contract excludes the hosted
traceback. The fixture checks the diagnostic text and exit status as
well as the full output.

Use `pascal,llvm-stream` for a Pascal program. It implies the
`llvm-integers` capability for that frontend. The entry uses `main`
and the same streams. Simple closed procedures can write integer and
text fragments through `WriteLn` and `IntToStr`. The frontend emits
the typed bytecode once. The scalar compiler uses its exact conversions,
including the 32-bit mask on narrower shifts, when compiling the
program body and each inlined call. Units, escaping procedure values,
runtime branches and arbitrary library calls are outside this subset.

For an ordinary Pascal integer function, `pascal,llvm-integers` enables
wrapping negation, complement and masked shifts, and truncating
division and remainder by a known nonzero constant. The minimum
integer divided by minus one wraps without evaluating a potentially
undefined LLVM division. Dynamic divisors still require an exception
path. None of these flags puts a parser or a heap on the target.

## Managed calls and exceptions

Build the selected frontends with `llvm-control` and include `--calls` when
building the test archive with `ci.py`, `check.py` or `m68000.py`. Combine
it with `--storage` for a single archive that runs both suites. After
`features.py` has prepared the original sources, run a separate image.

```sh
python -B examples/console-gc/storage.py --calls --lumen target/bin/lumen-cli \
  --sources target/features/sources --out target/calls/exports \
  --archive-dir target/consoles --only ds
```

[The call controls](managed/calls.js) use the hosted VM as the order and
value reference. [The guest driver](managed/calls.c) also checks owner
counts, untouched outputs on failure, collection after the factory returns,
bad signatures, refused allocations, object rethrows and dispatch through
an existing receiver. A direct scalar export in the same bitcode must have
no helper call. The [runner](calls.py) requires a precise import set for
each language probe. The report credits a closure or handler only when
the corresponding call image returned a guest verdict. A missing image,
a compiler error and a wrong result stay distinguishable.

Use the subtraction variants to detect argument permutation. The C#
receiver also has a same-name public method with a different result.
Only an interface call selects the intended body. Five handlers that
discard an error check negative zero, NaN and allocation refusal in
addition to the hosted vectors. The driver fills the one-object
budget before throwing. The resource status must escape the catch,
keep the output untouched and leave the existing owner live.

## Host-driven suspension

Use `llvm-delegation` for the CLI and `--suspension` for the archive.
They can be combined with `llvm-control` and `--calls`. Rebuild the C#
fixtures through `features.py` before collecting the reference.

```sh
python -B examples/console-gc/suspension.py --lumen target/bin/lumen-cli \
  --sources target/features/sources --out target/suspension/exports \
  --archive-dir target/consoles --only ds
```

[The runner](suspension.py) compares host traces for async functions,
generators, coroutines and signals. It keeps sources, diagnostics and the
ABI of every generated factory under `exports/witnesses`. [The C fixture](managed/suspension.c)
forces collection while suspended. It checks three nested source functions,
failures at all four child allocations, early close, cleanup on throw,
rejection reporting, FIFO ordering, reentry and resource refusal.
The C caller is a test host. It chooses the checkpoint explicitly. See
[the frame contract](../../docs/portable-runtime-services.md#frame-abi-and-host-contract)
for the supported subset and the empty-queue shutdown rule.

## Physical test captures

Run **Console GC and native language tests** manually with
`device_metrics` enabled to keep the images for a hardware run. The ordinary emulator workflow omits
the test stack and allocator counters. Locally add `--device-metrics` to
the initial archive build and `--device` to `interop.py`. Use the same
archives for the remaining suites. After a successful emulator run,
prepare a test directory from those exact binaries.

```sh
python -B examples/console-gc/hardware.py --pack ds --root target \
  --build "$BUILD_ID" --out results/device-ds
```

The root contains the suite directories, including their linked tests and
reports. Use the same build ID for every target, typically the source SHA.
For the early interoperability check add `--phase 3`. Phases 5, 6, 7 and 8
add storage, calls, suspension, then language features and original tests
in order. Phase 9 also needs all other suites, including the managed pairs
on DS and GameCube. A negative control cannot be a hardware test image.

1. Unpack each workflow artifact as `results/device-PLATFORM/`. Keep its
   files together. Read `plan.json` for the image name, ID, SDK compiler
   and hashes. The image to boot is under `SUITE/tests/KEY/`.
2. Run each image on the physical machine. Save a separate debug log
   (`.log`) or a straight-on photo (`.png`, `.jpg`) under `evidence/`.
   Keep the entire bright grid, the ID and the four interop lines legible.
   Preserve the original image, map, ELF, manifest and raw capture.
3. Copy `capture.template.json` to `capture.json`. Set `physical_device`
   to true only for a real run. Enter model, loader, SDK, capture time
   with UTC offset, and the actual test clock frequency in ticks per
   second for the SDK and video mode. Set each `evidence` to the file name
   relative to that directory. Optionally enter the grid crop in pixels
   as `[left, top, right, bottom]`, with the last two edges exclusive.
   For interop, copy the four uppercase lines from the display into
   `lines` in order. Debug logs must contain the same lines.
4. Check the directory with the matching build and phase. A photo needs
   Pillow. The command without `--require` also reports incomplete runs.

```sh
python -B examples/console-gc/hardware.py --root results --build "$BUILD_ID" \
  --out results/physical.json --phase 9 --require
```

| Pair | First value | Second value |
|---|---|---|
| I T | Guest image ID | Longest probe stage in device ticks |
| M S | Peak simultaneous requested bytes | Bytes touched on the dedicated test stack |
| P F | Longest GC poll without a finish | Longest finishing GC step |
| D C | Longest measured frame | XOR of the other seven words |

The device clock covers the lifetime and arena probes, the GC workloads
and the typed interop calls. Each is one stage. Only the GC loops time
individual frames and collector steps. Use the SDK timer frequency, not
the CPU frequency unless they coincide. A zero pause is below the clock
resolution. The timer must not wrap within an interval. Keep the 256-byte
guard untouched. The counter tracks live allocator requests, including
the slab, within an already reserved arena. Neither this count nor the
test stack watermark measures the SDK's own dynamic memory or caller
stack. See the baseline for static section sizes. Never add live bytes
inside an arena to its reservation a second time.

`conformance.py --artifacts results --build "$BUILD_ID" --matrix` combines
these directories with the matching emulator artifacts. Missing device
data never counts toward a physical gate. The earlier gates need a DS, a
PowerPC, a MIPS and a Mega Drive. Phase 9 requires all eleven. The checker
detects stale and damaged captures. Operator attestation and review of
the source photos still matter. The record format cannot authenticate a
physical device.

## Optional packed bytecode

Build the producer on the host. Include `--packet` when creating the DS
or GameCube test archive. Boot both the direct and mixed images with the
same SDK setup as the other fixtures.

```sh
cargo build --locked -p lumen-vm --no-default-features \
  --features portable-package-builder --example pack_kernel
python -B examples/console-gc/check.py --only ds --client --packet \
  --lumen target/debug/lumen-cli --target-dir target/consoles
python -B examples/console-gc/packet.py --only ds --out target/packet \
  --archive-dir target/consoles --lumen target/debug/lumen-cli \
  --producer target/debug/examples/pack_kernel
```

The same native JavaScript export calls the same typed import. The
first C implementation computes the result directly. The second
dispatches to a verified module in `lumen-vm` and returns to AOT code.
The producer uses the shared VM instruction encoders. This fixture
does not require a parser or JIT on the console. It checks refusal of
a missing service, a truncated package, a one-byte staging shortfall
and a foreign module key. Inspect `measurement.json` for full sizes
and mixed-minus-direct deltas. The direct link must discard the loader
and the portable interpreter.

### Replacing a module at a safe point

Add `,portable-generator` to the producer feature list above, replace
`--packet` with `--reload` on `check.py` and pass `--reload` to
`packet.py` as well. Choose a separate output directory. This is the
DS and GameCube configuration used in CI. It adds an image with eight
compatible versions and one deliberate frame mismatch. The same native
entry crosses the same import for all three images.

The third image checks a truncated input, incompatible code, refusal
during a native borrow, overlap limits, new calls, a retained closure,
a suspended generator and accumulated host state. The test compares
`Slot::usage` against the allocator's own counter before and after the
swap. It runs four sessions. Each must release all allocations before
the test arena can reuse its storage. The separate `reload_delta`
in `measurement.json` includes nine embedded files, the additional
test code and any change in link alignment. The packet and reload
comparisons use the same test archive, including allocation counters.


## CI and diagnostics

The [console workflow](../../.github/workflows/consoles.yml) checks the
standalone heap profiles, host runner and adapter. On pushes to main,
matching pull requests and manual runs, GitHub-hosted jobs share one build
of the CLI and Test262 adapter. Each of the eleven platforms gets an
independent job for the language batches, mixed-language game and negative
control, plus the standalone feature probes. A failure leaves the other platforms running. Each job caches its
SDK and emulator downloads. Vita3K uses Ubuntu 26.04 for its runtime
libraries and checks the rolling release digest on each run. The other
builds use Ubuntu 24.04. A separate Ubuntu ARM64 job replays the GBA
language, game, feature, ABI, trap, interop, storage, call and suspension images with
native mGBA, using the same manifests.
The hosted compiler is pinned
to Rust 1.98.0 for the [Unicode 17 case mapping data](https://github.com/tc39/test262/blob/be13516fb6441b950ba8a3df97eb34062c186972/test/staging/sm/String/string-upper-lower-mapping.js#L12).
Rust 1.100.1 uses Unicode 18 and disagrees with that staging fixture.
On Linux, Test262 workers limit each requested engine stack to 16 MiB and
report that size to the engine's recursion guard. The 512 MiB driver
stack is separate. Workers retire between tests if reserved address space
reaches half the 2 GiB limit. This accounts for suspended coroutine stacks that the
heap allocation counter cannot see.
The summary job combines the `emulator-*` artifacts. Its table shows
the outcome of each stage and the passed and reported cases by
language and console. C# uses the `cil` cases. The Test262 row covers
the numeric adapter only. Full hosted Test262 counts appear separately
when available. CPU checks do not count as emulator passes. A dash means
no result, ERR indicates a missing or failed boot, and partial counts
cover only the batches that reported results. Failed case names and
runner errors appear below the table. To render the same summary locally,
run `python -B examples/console-gc/matrix.py target/consoles target/game`.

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
