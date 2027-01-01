# Test the consoles

Eleven consoles run the same native checks. Use [ci.py](ci.py) to link, boot and
check one set of images. Use [run_tests.py](run_tests.py) to replay existing
images. Both default to all eleven targets. Missing emulators, crashes, timeouts,
unreadable results and failed cases cause a nonzero exit.

| Suite | Script | What it checks | Consoles |
|---|---|---|---|
| `consoles` | [ci.py](ci.py) | The collector: object lifetimes, scene reload, 96-actor load | All |
| `contract` | [contract.py](contract.py) | Generated code calls C, and C calls generated code. Math, memory, status paths and a trap | All |
| `trap` | [source_trap.py](source_trap.py) | A trap leads back to its source line | All |
| `interop` | [interop.py](interop.py) | Numbers and bytes from generated code to C and the SDK | All |
| `services` | [services.py](services.py) | The managed runtime: records, closures, arrays, text, tables, exceptions, fibers | All |
| `packet` | [packet.py](packet.py) | Native and bytecode dispatch, and replacing a module | DS, GameCube |
| `programs` | [programs.py](programs.py) | Whole programs of every language against the hosted VM | DS, GameCube |
| `game` | [game.py](game.py) | A C [game loop](GAME.md) that owns a script per actor | DS, GameCube |

Whole programs need the dynamic runtime. A program whose code does not fit in the
memory of the console is reported and left out. A Python program carries a library
of about 4 MB of bitcode and a GDScript program one of about 1.7 MB. Neither fits on
the DS. `programs.py`,
`game.py` and `services.py` also run on your own machine, without an SDK or an
emulator.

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
cargo build --locked -p lumen-llvm --example console_contract
python -B examples/console-gc/ci.py --target-dir target/consoles --only ds \
  --compiler target/debug/examples/console_contract \
  --storage --number-map --array-sum --calls --suspension --reload --dynamic-codecs
python -B examples/console-gc/run_tests.py --target-dir target/consoles --only ds
```

`--compiler` builds the archives first. The service options select what goes into
them. Every console needs the first five for the `services` suite. DS and GameCube
also need `--reload` and `--dynamic-codecs`. Omit `--only` for the whole matrix or
pass several names.

The other suites write a case batch and boot it with the same archives.

```sh
python -B examples/console-gc/services.py --only ds --out target/services/exports
python -B examples/console-gc/ci.py --target-dir target/services --only ds \
  --archive-dir target/consoles --cases target/services/exports --config drivers.json
```

`interop.py` and `source_trap.py` take the same options plus `--compiler`.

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
python3 -B examples/console-gc/ci.py --target-dir target/nintendo --only gc wii wiiu gba 3ds \
  --compiler target/debug/examples/console_contract
```

Pass `--only gc wii` to both commands to install and boot just the
PowerPC GameCube and Wii tools. Add `--cache PATH` to the setup command
to retain the verified downloads. Each installation needs a new
`--out` location on a Linux filesystem. Source `env.sh` in each shell
that will build or run the tests.

The same installer accepts one additional platform per installation
with `--only ds`, `--only psp`, `--only vita`, `--only psx`, `--only n64` or `--only md`.
Use the platform-specific host dependencies from the workflow. The first
N64 installation builds ares from source and caches the executable and
resources, so use a trusted cache directory. For Vita3K use Ubuntu 26.04.

The installer fetches just the SDK layers of [devkitPPC](https://hub.docker.com/r/devkitpro/devkitppc/tags)
and [devkitARM](https://hub.docker.com/r/devkitpro/devkitarm/tags) with
[ORAS](https://oras.land/docs/commands/oras_blob_fetch/). It extracts
[Dolphin 2609b](https://dolphin-emu.org/download/),
[Azahar 2127.1.1](https://github.com/azahar-emu/azahar/releases/tag/2127.1.1),
[Cemu 2.6](https://github.com/cemu-project/Cemu/releases/tag/v2.6),
[Vita3K 4833](https://github.com/Vita3K/Vita3K-builds/releases/tag/4833)
and Ubuntu's mGBA core. The DS tools only work in `/opt/wonderful`, which
has to be an empty directory that you own.

BlocksDS and LLVM 24 for the Mega Drive replace their builds in
place. The installer takes the current one and checks it against the
digest in the index of the same project, so these are not pinned.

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
for a small scene. The remaining 60 slots hold the cases of the suite. A
larger suite is split into batches, and all batches run. Code 254 is reserved for an injected test failure. A 255 indicates
an unexecuted built-in check.

Every manifest binds the image name, ID, platform, SHA-256 digest and
ordered cases. The suite identity covers the bitcode, the C driver and the
names. A run rejects mixed suites. Pass
`--cases DIR` to pin a specific prepared batch. These checks detect stale
builds and damaged reads. They do not authenticate untrusted code.

Each image keeps its own manifest. For a multi-image suite, the builder
writes an ordered index under `tests/index.json` and places the images in
`tests/batch-N/PLATFORM`. Replay reads the index automatically. Use
`--cases DIR` once for each batch, in order, to pin or relink a whole set.
The runner rejects missing, duplicate and out-of-order batches. A failed
build invalidates its old manifest.

## Add a case

- A program of a language: add it under [programs/](programs) with an entry in
  [acceptance.json](programs/acceptance.json). Its output has to match the hosted VM.
- An operation that every language must have: add it to
  [feature_sources.py](feature_sources.py). [probes.py](probes.py) turns the
  table into one program per language and prints every value.
- A service of the managed runtime: add a check to
  [managed/services.c](managed/services.c) and its name to `CHECKS` in
  [services.py](services.py).
- An operation of the shared IR: add it to
  [console_contract.rs](../../crates/lumen-llvm/examples/console_contract.rs)
  and [contract.c](contract.c).

After a change in the C declarations of the runtime, write
[managed/services.h](managed/services.h) again.

```sh
LUMEN_WRITE_SERVICES=1 cargo test -p lumen-vm --no-default-features --lib aot_abi \
  --features aot-init,aot-traps,aot-array,aot-observe,aot-string,aot-table,aot-number-map,aot-array-sum,aot-call,aot-jobs,aot-delegate,gc-minimal
```

## Subnormal numbers

Some checks use subnormal numbers. The GameCube, Wii and Wii U guests clear
[PowerPC FPSCR bit 29](https://bitsavers.computerhistory.org/components/motorola/PowerPC/2001_MPCFPE32B_PowerPC_Programming_Environments_Manual_Rev_2.pdf#page=63).
The 3DS and Vita guests clear the [VFP flush-to-zero bit](https://support.arm.com/documentation/dui0204/g/neon-and-vfp-programming/vfp---neon-system-registers/fpscr--the-floating-point-status-and-control-register?lang=en).
All restore the original state after the tests. On N64 the native module
uses [software arithmetic](README.md#experimental-cpus).

The PowerPC [target](powerpc750-none-eabi.json) selects `-crbits`
to avoid a `crnand` instruction absent from [Cemu's interpreter](https://github.com/cemu-project/Cemu/blob/v2.6/src/Cafe/HW/Espresso/Interpreter/PPCInterpreterImpl.cpp#L637-L678).
The runtime archive, the C objects and the generated code all follow it.
The object emitter and the [CPU probes](check.py) also reject that opcode
in executable sections before the guest can hang.
Cemu 2.6 also reports [unsupported FPSCR writes](https://github.com/cemu-project/Cemu/blob/v2.6/src/Cafe/HW/Espresso/Interpreter/PPCInterpreterFPU.cpp#L502-L522).
Wii U native exports therefore call the compiler's software helpers for
scalar floating-point addition, subtraction, multiplication and division.
These calls preserve the PowerPC floating-point argument registers and
run in the guest. The SDK benchmark and shared GC archive remain unchanged.
This costs extra code and execution time. Check other floating-point
operations separately if they depend on subnormals.

## Test262

`programs.py` compiles the scripts in [programs/test262.json](programs/test262.json)
as whole programs. The file names the revision of the checkout.

```sh
python -B examples/console-gc/programs.py --origin test262 --test262 /path/to/test262
```

This shows that these scripts behave the same after compilation. It is no
conformance run. Test262 also needs the [suite's execution modes, harness and host
hooks](https://github.com/tc39/test262/blob/main/INTERPRETING.md). The
[Test262 runner](../../crates/test262-runner/src/main.rs) has those and tests the hosted VM.
Inspect the totals in `test262-report/summary.json` even if it exits successfully.

```sh
TEST262=/path/to/test262 cargo run --locked --profile fast -p test262-runner -- annexB built-ins harness intl402 language staging
```

## Build measurements

After running every suite of a console, collect one report. The root contains a
folder per suite, as in the [workflow](../../.github/workflows/consoles.yml). Use a
fresh root for the second build and keep the same SDK and CLI for both runs.

```sh
python -B examples/console-gc/baseline.py --root target --only ds
python -B examples/console-gc/baseline.py --root second --only ds --compare target/baseline/ds.json
```

The JSON in `baseline/` includes allocated ELF sections, map and image
hashes, the guest verdict for each case, compiler versions and the
separate CPU probes. The comparison fails on changes to probe
measurements or section totals. It ignores per-run
identifiers, packaging and emulator time. Inspect the link maps and
tool versions before accepting a size change. A sentinel measures bytes
touched by the probe on its stack. Peak allocation requests exclude
allocator overhead and do not measure the full SDK process.

### RAM limits

Use [ram.py](ram.py) on a linked 32-bit image whose allocated sections all
reside in one contiguous RAM region. Give all sizes in bytes. For example,
the following estimate uses 4 MiB of main RAM, an additional 512 KiB heap,
64 KiB of stack and 1 MiB for other residents and margin. Replace these
allowances with the actual host's numbers.

```sh
timeout 60 python -B examples/console-gc/ram.py --elf game.elf \
  --budget 4194304 --heap 524288 --stack 65536 --reserved 1048576
timeout 60 python -B examples/console-gc/ram.py --budget 65536 \
  --probes target/consoles/thumbv5te-none-eabi/ds-cpu.json
```

The image spans the first allocated byte through the last, including
alignment gaps and zero-fill. Count only extra heap and stack outside
the image. Leave out file-only debug sections. A negative remainder
returns exit status 1. The check cannot establish fit for separate RAM
banks, overlays or code executed from ROM.

The second command checks the three ARM9 CPU examples against a 64 KiB
regression budget each. It uses their stack watermarks and full reserved
arenas, including the arena in `.bss` only once. This checks those specific
runs. For a game also budget the SDK, code and data loaded during scene
changes, graphics and sound work buffers, and room for interrupts.
Verify peak usage and frame time on the target.

For hosted dynamic programs, compile the C driver with a fixed heap
budget to catch excess requests and memory retained after shutdown.

```sh
timeout 60 clang -O2 -DLUMEN_HOSTED -DLUMEN_PROGRAM_HEAP=524288 \
  -I examples/console-gc/programs -c examples/console-gc/programs/driver.c -o driver.o
```

Link this object in place of the usual hosted driver. The limit covers
requests reaching the host allocator, including slabs and cached size
classes. Resizing temporarily needs space for both blocks, as it does on
the console. The driver reports peak bytes, bytes still held at exit and
refused requests on stderr. A refused request can succeed on retry after
releasing cached blocks. Exit 71 means bytes remained after teardown.
The counters exclude system allocator overhead, the linked image and stack.
Use the archive's `minimal` feature for 8 KiB slabs and a 32 KiB cache
ceiling even on a desktop. The host still has its own pointer width and
ABI. Cross-check the linked target and measure the real device as well.

## Freestanding ABI and trap test

After building a platform's archives, run the contract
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
cannot pass. Normal version 1 reports keep all 64 verdict bits.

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

## Standalone programs

[programs.py](programs.py) compiles ordinary programs of each frontend with
`compile --backend llvm`, links them with [programs/driver.c](programs/driver.c)
and the dynamic runtime, runs them and compares standard output and the exit
class with `lumen-cli PROGRAM`. It builds the runtime archive for this machine
itself.

```sh
python -B examples/console-gc/programs.py --origin acceptance probe
```

| Origin | Programs |
|---|---|
| `acceptance` | Programs written for this test, listed in [acceptance.json](programs/acceptance.json) |
| `probe` | One generated program per language that prints every operation of [feature_sources.py](feature_sources.py) |
| `test262` | The scripts of [test262.json](programs/test262.json) |
| `corpus` | The other language samples in this repository |

Use `--language`, `--filter` and `--limit` to select programs and `--json PATH`
for a report. `--wasm` runs them as WebAssembly modules under Node.

`--only` with `--out` writes console case batches. `--archive-dir` also boots
them. `--services` names the optional services in those archives, and a program
that needs another one is reported and left out.

```sh
python -B examples/console-gc/programs.py --only gc --services dynamic-codecs \
  --out target/programs/exports --target-dir target/programs/work --archive-dir target/consoles
```

## Source lines of a trap

The guests of [source_trap.py](source_trap.py) publish a trap code, build ID, program
counter, return address, anchor address and offset. Keep the unstripped ELF
with the image and manifest, and pass the hexadecimal values to
[symbolize.py](symbolize.py).

```sh
python -B examples/console-gc/symbolize.py target/trap/tests/ds/lumen.elf \
  --id "$ID" --anchor checked_sum --base "$BASE" --pc "$PC" --trap-label
```

## Managed services

[services.py](services.py) runs one C program against the managed runtime:
initialization, records, captured cells, arrays, text, tables, exceptions, fibers,
jobs and delegates. The program uses only the C interface, so it needs no compiler.
It checks results, owner counts, failures and event order. Without `--only` it runs on
your own machine.

```sh
python -B examples/console-gc/services.py --target-dir target/console-programs
```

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
Every suite of the console has to be present and passed. A negative control
cannot be a hardware test image.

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
4. Check the directory with the matching build. A photo needs
   Pillow. The command without `--require` also reports incomplete runs.

```sh
python -B examples/console-gc/hardware.py --root results --build "$BUILD_ID" \
  --out results/physical.json --require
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

Missing device data never counts as a pass. `--require` needs a run of all eleven
consoles. The checker detects stale and damaged captures. Operator attestation and review of
the source photos still matter. The record format cannot authenticate a
physical device.

## Optional packed bytecode

[packet.py](packet.py) compares a generated function that calls a C
implementation with one that dispatches to a verified module in `lumen-vm`
through the same typed import. With `--reload` it also replaces that module at a
safe point. The [producer](../../crates/lumen-vm/examples/pack_kernel.rs) runs
on the host, and the console needs no parser or JIT. The archives need `--reload`.

```sh
cargo build --locked -p lumen-vm --no-default-features \
  --features portable-package-builder --example pack_kernel
python -B examples/console-gc/packet.py --reload --only ds --out target/packet \
  --compiler target/debug/examples/console_contract \
  --producer target/debug/examples/pack_kernel --archive-dir target/consoles
```

## CI and diagnostics

The [console workflow](../../.github/workflows/consoles.yml) runs on pushes to
main, matching pull requests and manual runs. One job builds the CLI and the
generators, and the other jobs share them. Each of the eleven platforms gets a job of
its own that runs every suite in the table above, the injected failures and the size
measurements. A failure leaves the other platforms running. Each job caches its
SDK and emulator downloads. Vita3K uses Ubuntu 26.04 for its runtime
libraries and checks the rolling release digest on each run. The other
builds use Ubuntu 24.04. A separate Ubuntu ARM64 job replays the GBA images
with native mGBA, using the same manifests. The `programs` job runs the
programs, the game loop and the managed services on the host.

The summary job combines the `emulator-*` artifacts. It fails when a stage of any
platform is missing or did not pass. Its table shows the outcome of each stage and
the passed and reported cases per group and console. A dash means
no result, ERR indicates a missing or failed boot, and partial counts
cover only the batches that reported results. Failed case names and
runner errors appear below the table. To render the case table of local folders, run
`python -B examples/console-gc/matrix.py --folders target/consoles target/services`.

The report directory defaults to `TARGET/reports`. Read `summary.json`
or import `junit.xml`. The reports include every batch. When there are
several, each run is named `batch-N/PLATFORM`. Every boot has a fresh directory
with its logs, record and final frame.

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
