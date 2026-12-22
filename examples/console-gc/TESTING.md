# Cross-language console tests

Use [ci.py](ci.py) to compile, link, boot and check the same suite on one or
more consoles. Use [run_tests.py](run_tests.py) to replay existing images.
Both default to all eleven targets. Missing emulators, crashes, timeouts,
unreadable results and failed cases cause a nonzero exit.

The Lumen CLI no longer has the standalone export options (`--llvm-exports`,
`--llvm-function`, `--llvm-params`). The scripts that build language cases,
game objects and test archives still pass them: `cases.py`, `check.py --lumen`,
`library.py`, `features.py`, `storage.py`, `suspension.py`, `originals.py`,
`interop.py`, `numeric_reference.py`, `packet.py`, `source_trap.py` and
`m68000.py`. They stop at the compile step, and so does a `ci.py` run that
builds its archives. Replaying existing images with `run_tests.py`, the
[standalone programs](#standalone-programs), the
[trap test](#freestanding-abi-and-trap-test) exporter and the inventory checks
do not use these options.

The [default suite](cases/suite.json) exercises all five VM frontends
through JavaScript, TypeScript, Lua, Luau, Python, GDScript and Pascal.
Each update runs with native inputs and drives
the [same two-actor scene](scene.c) for 64 frames. The host transfers its
counted root, polls the GC between calls, verifies positions and checks
that the graph dies at unload. A second update in each language modifies
the numeric fields of a managed object. Other cases cover Python loops, packed values, cycle collection and repeated scene loads.

The guest includes the freestanding Lumen heap, target support code and
compiled functions. The examples keep managed state in the C and Rust
host. Arbitrary scripts that allocate their own language objects, call
built-ins, throw exceptions or import modules still require their
language runtime. See the [ownership rules](../../docs/console-gc.md#llvm-ownership-contract).

## Run locally

Run from the repository root with Python 3.10 or later. For the DS,
install the [CPU toolchain](README.md#build-and-run-the-cpu-checks),
[BlocksDS](https://blocksds.skylyrac.net/docs/setup/linux/). A complete run also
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
for just the built-in probes without an extra suite.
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
required for these tests. Install the [CPU toolchain](README.md#build-and-run-the-cpu-checks)
and the Python packages above. The corresponding system dependencies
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

The [suite builder](cases.py) reads a JSON file like
[cases/suite.json](cases/suite.json). `functions` names a source file, the
exported function, the input types and the result type. `cases` lists checks
with inputs and expected results, a `scene` or a `record`. Use `--suite PATH`
with `ci.py` to replace the default language suite, and repeat the flag to
combine suites. The builder compiles through `--llvm-exports`, so it cannot
compile a suite now.

## Borrow a managed record

The [guest](src/record.rs) allocates two linked objects. Each owns an
array of doubles with `speed` in slot 0 and `x` in slot 1. The source
updates `body.x` and returns the new value. The guest checks the return
value, both fields and the lifetimes of both objects over 64 calls.
Only one caller handle survives each handoff. A final collection has to
reclaim both objects. Field order deliberately differs from the Pascal
declaration.

The accepted record inputs are [JS](cases/record.js), [TS](cases/record.ts),
[Lua](cases/record.lua), [Luau](cases/record.luau), [Python](cases/record.py),
[GDScript](cases/record.gd) and [Pascal](cases/record.pas).

This is an explicit C binding. The host supplies the doubles in a live array
for the whole call. A language object with custom getters, overloaded
operators, descriptors, proxies or metamethods requires its runtime.

See [Test compiled game updates](GAME.md) for the two-actor fixture.

## Test262

```sh
python -B examples/console-gc/ci.py --target-dir target/consoles --config drivers.json --test262 /path/to/test262
```

Building the operator images needs `cases.py`, so this command stops at the
compile step. The hosted-only run below works. The rest of this section
describes the adapter and the results of an earlier run.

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
cargo build --locked -p lumen-llvm --example console_contract
python -B examples/console-gc/contract.py --only ds \
  --compiler target/debug/examples/console_contract --out target/contract/exports
python -B examples/console-gc/ci.py --target-dir target/contract --only ds \
  --archive-dir target/consoles --cases target/contract/exports
```

The generated module uses the shared IR and the `lumen-llvm` backend. It sends a pointer through C and back, reads the address of a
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
catalog before a build. `--llvm-console ds` selects the settings of one
console for an LLVM build, and `--llvm-console portable --emit llvm-bc`
writes the target-neutral handoff.

The scripts link bitcode, set the target layout and run target optimization
before emitting objects. Text listings are for inspection. Mega Drive
uses the pinned LLVM 24 snapshot for rustc bitcode and the game. Keep
the MOVEM workaround in place when changing the toolchain. The N64 ABI
requires software floating point and reserves the global pointer across
interrupts. The Wii U driver selects the common 750 ISA for CPU tests
and replaces affected floating point operations for Cemu.

## Standalone AOT feature probes

The [feature runner](features.py) tries each source example separately with
the standalone LLVM exporter. [Script fixtures](feature_sources.py) cover
seven inputs. The exporter is gone from the CLI, so the runner cannot compile
the probes now. The [conformance plans](conformance/README.md) list the
examples that were assigned to each group.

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

[programs.py](programs.py) compiles ordinary programs of each frontend with
`compile --backend llvm`, links them with [programs/driver.c](programs/driver.c)
and the dynamic runtime, runs them and compares standard output and the exit
class with `lumen-cli PROGRAM`. It builds the runtime archive for this machine
itself.

```sh
python -B examples/console-gc/programs.py --origin acceptance
```

Use `--language`, `--filter` and `--limit` to select programs and `--json PATH`
for a report. `--wasm` runs them as WebAssembly modules under Node. `--only`
with `--out` writes console case batches instead. Booting them with
`--archive-dir` needs archives from a console build with `--dynamic`, and that
build stops at the compile step now.

The [trap probe](source_trap.py) guests publish a trap code, build ID, program
counter, return address, anchor address and offset. Keep the unstripped ELF
with the image and manifest, and pass the hexadecimal values to
[symbolize.py](symbolize.py).

```sh
python -B examples/console-gc/symbolize.py target/trap/tests/ds/lumen.elf \
  --id "$ID" --anchor depth_probe --base "$BASE" --pc "$PC" --trap-label
```

## Storage, call and suspension fixtures

[storage.py](storage.py) and [suspension.py](suspension.py) compare one export
at a time with the hosted VM. The C drivers in `managed/`, such as
[calls.c](managed/calls.c) and [suspension.c](managed/suspension.c), check owner
counts, failures and event order. Both scripts need the standalone export, so
these images cannot be built now. The
[conformance plans](conformance/README.md) record the assigned examples.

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

[packet.py](packet.py) compares one native export that calls a C
implementation with one that dispatches to a verified module in `lumen-vm`
through the same typed import. The reload variant replaces that module at a
safe point. The [producer](../../crates/lumen-vm/examples/pack_kernel.rs) runs
on the host, and the console needs no parser or JIT.

```sh
cargo build --locked -p lumen-vm --no-default-features \
  --features portable-package-builder --example pack_kernel
```

The script compiles its native export through `--llvm-exports`, so it cannot
build the image now.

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
language and console. The Test262 row covers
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
