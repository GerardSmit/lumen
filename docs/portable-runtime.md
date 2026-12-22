# Portable Lumen runtime for AOT, bytecode and hot reload

**Design proposal · Updated 17 December 2026**

This is a record of the design. Parts of it have been overtaken. The standalone export of single
functions, described below as the existing compiler, has been removed, and so has the CIL frontend.
Every ahead-of-time frontend now goes through [Lumen IR](lumen-ir.md), and the
[LLVM backend](llvm.md) compiles whole programs against the dynamic runtime. The measurements
belong to the builds of their date.

## Recommendation

**Use one runtime crate.** Select `lumen-vm` services with
[Cargo features](#one-runtime-crate). Apply the same
[feature and reuse rules](#workspace-feature-plan) to all workspace crates.

Keep the existing standalone numeric compiler small. Add a second way to
compile a function when it needs managed services. The compiler should emit
calls to a selectable set of runtime helpers, and the linker should include
the helpers the application actually uses. A console should be able to run
a compiled function that allocates an array or catches an exception without
also shipping a parser, interpreter or JIT.

**Current priority is [general-purpose standalone AOT](#general-purpose-standalone-aot)
across every language.** The initial target, numeric and array experiments
are recorded in the [implementation log](portable-runtime-progress.md).
Preserve existing platform coverage. Defer additional platforms, reload
features and optimization work unless needed to unblock ordinary programs
or meet an existing target budget.

Keep the existing scalar ABI usable throughout.

This proposal changes the compiler/runtime boundary. It leaves the existing
frontends, bytecode formats, hosted VM and native backends in place. The
first milestone does not require a new IR, a new collector, a universal
object layout or a patch delivery system.

| Decision | Recommendation | What would change it |
|---|---|---|
| Where language behavior lives | Keep semantic choices in the frontend and language adapter. Share mechanisms below them. | Two implementations prove equivalent under differential tests and share the same ownership contract. |
| Where to lower managed operations | Describe effects in Lumen before LLVM lowering. Reuse existing code generation for ordinary calls and branches. | The prototype demonstrates that the existing IR cannot preserve a required lifetime or control edge. |
| How to ship on DS | Start with statically linked native code and selected services. Keep the interpreter optional. | A measured application requires late-bound code and fits the additional memory budget. |
| How to support reload | Use stable dispatch entries only at declared reload boundaries. | A target cannot afford the measured indirection or simultaneous versions. Ship a fixed image there. |

## Goal and scope

Lumen compiles standalone programs and embeddable modules through LLVM.
A program can run without Ember. Ember consumes Lumen through native imports
and exports. Lumen has no dependency on Ember.

### Ownership

| Area | Lumen | Ember |
|---|---|---|
| Program lifecycle | Language initialization, module state, callable exports and cleanup | Engine entry points, game startup, frame loop, timing, VSync and shutdown |
| Host services | Typed imports, calling conventions, callbacks and binding generation | Engine API declarations, platform adapters, rendering, audio, controllers, assets, filesystems and saves |
| Builds | Compiler targets, runtime archives, objects, symbols, module metadata and link requirements | Game manifests, SDK selection, asset pipeline, final game linking, image packaging and distribution |
| Execution | Allocation limits, GC, task and coroutine primitives, language ordering | Budgets across engine systems, service completions and scheduling within a frame |
| Development | Source locations, counters, compatible code replacement and safe retirement | Profiling UI, file watching, reload triggers, game-state migration and recovery |
| Validation | Compiler and runtime conformance, ABI probes, memory and timing measurements | Playable game acceptance, frame budgets, device qualification and release approval |

### Portability criteria

Use the [console fixtures](../examples/console-gc/TESTING.md) only to test Lumen.
For each of the eleven targets, compile a stateful program, link it to a minimal
test host and compare its exports, initialization and typed native calls with
the hosted reference. Report unsupported features at build time with source
locations. Record runtime cost and distinguish emulator runs from hardware
measurements. The fixture may boot an image solely to exercise these checks.
Existing game fixtures are test inputs, with no public engine API.

### Console matrix

The compile targets come from [check.py](../examples/console-gc/check.py) and
[m68000.py](../examples/console-gc/m68000.py). All eleven use 32-bit pointers.
RAM is the hardware total before the SDK, stacks and assets take their share.
The last column is a proposed first goal.

| Console | LLVM target and CPU | Byte order | `double` arithmetic | Main RAM | First goal |
|---|---|---|---|---:|---|
| Mega Drive | `m68k`, M68000 | Big | Software | 64 KiB | Minimal |
| GBA | `armv4t`, arm7tdmi | Little | Software | 256 KiB + 32 KiB fast | Minimal |
| PlayStation | `mipsel`, MIPS I, O32 | Little | Software | 2 MiB | Managed |
| DS | `armv5te`, arm946e-s | Little | Software | 4 MiB | Managed |
| Nintendo 64 | `mips64`, MIPS III, N32 | Big | Software by choice | 4 MiB | Managed |
| GameCube | `powerpc`, 750 | Big | Hardware | 24 MiB | Managed |
| Wii | `powerpc`, 750 | Big | Hardware | 24 + 64 MiB | Managed |
| PSP | `mipsel`, MIPS II, O32 | Little | Software, `float` in hardware | 32 MiB | Managed |
| 3DS | `armv6k`, mpcore, VFPv2 | Little | Hardware | 128 MiB | Managed |
| Vita | `armv7`, cortex-a9, VFPv3 | Little | Hardware | 512 MiB | Managed |
| Wii U | `powerpc`, 750 | Big | Hardware, software in test builds | 2 GiB | Managed |

N64 uses software arithmetic because the CPU [traps on subnormals](console-gc.md#sdk-benchmarks).
Wii U test and game objects use it to work around [Cemu](../examples/console-gc/TESTING.md#test262).
Check whether a hardware build can drop that workaround.

Adding another console later needs an LLVM backend for its CPU, a freestanding
Rust target, an SDK and an automated emulator.

## What existed when this was written

The term *AOT* covers several different products in Lumen. A function
working in one mode says little about which services it needs in another.

| Existing path | What executes | What a successful run establishes |
|---|---|---|
| [AOT-BC](aot.md) | Packaged language data, bytecode and any permitted deferred paths | The host can load and execute the package under that profile. Some paths can still need AST data. |
| [AOT-MC](aot.md#shared-vm-languages) | Native bodies integrated with the VM | The program runs with its host. A build with different helpers runs the bytecode instead. |
| Standalone LLVM exports (removed) | Target-native functions with a C ABI, including supported records and numeric aggregates | A particular exported function can run without a hosted VM. |
| [Console examples](../examples/console-gc/TESTING.md) | Functions and whole programs linked with target support code and a freestanding heap | The tested inputs produced the expected results on the named emulator. |

[The VM core](../crates/lumen-vm/src/lib.rs) already exposes a small
`no_std` configuration without the default `runtime` feature. The full
bytecode interpreter is not available in that configuration today.

AOT-MC stays as it is. It reuses the JIT's code generator, supports x86-64 and
AArch64 and is not part of the console plan. New native targets use LLVM.

### Baseline from the console probes

On 16 December 2026 a local Linux x86-64 run compiled the new probes once,
emitted objects for each target and linked them against existing console
runtime archives. All 37 exported probes passed on DS, GBA, GameCube, Wii,
Wii U, 3DS, PSP, Vita, PlayStation, N64 and Mega Drive. Each used four input
pairs. The other 69 examples were rejected **before** target execution.

| Input | Passed on each emulator | Rejected by the standalone exporter |
|---|---:|---:|
| JavaScript | 5 | 9 |
| TypeScript | 5 | 9 |
| Lua | 4 | 9 |
| Luau | 4 | 9 |
| Python | 3 | 10 |
| GDScript | 4 | 7 |
| Pascal | 3 | 8 |
| **Total** | **37** | **69** |

These are deliberately selected examples. They carry different weight
and cannot be converted into a language coverage percentage. The run did
not measure real hardware, GitHub-hosted runners or native ARM64 replay.
The exporter that rejected them is gone. The same
[fixtures](../examples/console-gc/feature_sources.py) are the `probe` programs of the
[program runner](../examples/console-gc/TESTING.md#standalone-programs), which compiles all of them.

* All eight inputs passed multiply-add, a loop and a logical condition.
  Python and Pascal division required dynamic dispatch for the chosen inputs.
* JavaScript `try/catch` reached an unsupported `PushHandler`. LLVM can represent the control
  flow. Lumen still has to specify the exception value, handler lookup,
  cleanup, ownership and propagation across calls.
* Some rejections occurred before the intended operation. For example, a
  dispatch probe that could not allocate its receiver tells us nothing
  about dispatch on an existing receiver. Split those cases as prerequisites
  become available.

The separate numeric Test262 adapter exercised 88 files and 6,814 assertions
in the measured checkout. It skipped 53,487 files. Keep those numbers separate
from the feature probes and the full hosted Test262 run. The same applies
to the existing scene tests, where C or Rust owns the managed state.

### What the rejections need

The 69 rejected probes fall into two groups. The first group holds candidates
for compilation without a managed runtime. None has been demonstrated yet.

| Probe | Rejected inputs | What has to be proven or added |
|---|---:|---|
| Helper call | 7 | A resolved call graph and known argument and result types. |
| Recursion | 8 | The same, plus a stack limit that behaves like the language's own overflow error or is a documented difference. |
| Absolute value | 7 | The built-in is not replaced, and the argument has the exact numeric type. |
| Divide | 2 | The divisor is a nonzero constant and both operands are floating point. A variable divisor needs exceptions. |
| Generic identity | 1 | A closed generic instantiation over `double`. |
| **Candidates** | **25** | |
| Strings, arrays, closures, allocation, exceptions, dispatch | 44 | Managed services from this proposal. |

In a dynamic language a resolved call requires a closed-world build. The
compiler must see every assignment to the binding. If it cannot prove the
target, report the assignment or escape that prevented it.

A standalone function has no interpreter to fall back to. A hosted guard that
fails can resume in the VM, but here every guard must be proven at compile time
or lead to a defined error. A candidate that cannot meet this moves to the
managed group. Record the proof or the reason for each one.

## Gaps in the LLVM path

These are properties of the current source. The existing probes avoid all of
them, so a green console matrix does not show that they are solved.

| Gap | Evidence | Consequence | Required change |
|---|---|---|---|
| Runtime calls have the wrong pointer width | The shared IR has [no pointer type](../crates/lumen-codegen/src/ir.rs). [External calls](../crates/lumen-llvm/src/lower.rs) declare addresses as `i64`. | On ten consoles a handle takes two argument words, so a C helper reads the wrong arguments. N64's N32 convention uses one register but expects a sign-extended address. | Mark pointer parameters and results on imports, as exports and local callees already do for parameters. |
| Runtime symbols are numbered | Calls use `lumen_import_N`. Addresses come from 64-bit slots named `lumen_symbol_N`. | Numbers are only meaningful inside one module. A 32-bit linker cannot fill a 64-bit address slot portably. | Named helper symbols and direct pointer-sized references. |
| Traps have no implementation | The lowering calls `lumen_trap`. No runtime or console example defines it. | The first function that can trap fails to link. | Define it in the target archive and report the code before halting. |
| Memory accesses claim no alignment | Every LLVM load and store is emitted with alignment 1. | CPUs without unaligned access load fields byte by byte. See the measurement below. | Carry known alignment from the parameter contract into each access. |
| Helper callers can unwind | Calls to unknown functions have no `nounwind`. | On ARM the object references `__aeabi_unwind_cpp_pr0`, which can pull an unwinder into the image. | Supply or discard the unwind data, and add `nounwind` only where it is proven. See [Unwinding](#unwinding). |
| Math can become library calls | `llvm.floor`, `llvm.sqrt` and `llvm.roundeven` became calls to `floor`, `sqrt` and `roundeven` on ARM9. | The link fails or results depend on each SDK's math library. | Supply one implementation. See [Math functions](#math-functions). |
| One section per object | Objects from the CLI and llvmlite put all functions in `.text`. Only the 68000 route passes `-function-sections`. | The linker cannot drop unused functions from a module. | Emit one section per function and per read-only table. |
| No debug information | The backend emits no source locations. | A crash address on a console does not map to a source line. | Emit line tables into the development ELF and strip them from the image. |

Two of these were measured on 16 December 2026 with Clang 22.1 at `-Oz` for
`arm946e-s`, on small handwritten LLVM functions that mirror the lowering.

* A function that reads two `double` fields, adds them and stores one took
  49 instructions with alignment 1 and 7 with alignment 8. The call to the
  software addition is the same in both.
* A call shaped like `lumen_v1_array_get_f64` passed the handle in `r2`
  with `i64` addresses. The C declaration expects it in `r1`.

Do not raise the alignment without a contract. A `double` at offset 4 in a
packed record is only four-byte aligned. Derive each access from the base
alignment promised by the caller and the field offset. Keep 1 when unknown.

## Execution model

```text
 Language source
           |
           v
 Existing frontend and language-specific metadata
           |
           +----> Lumen bytecode ------------------> optional interpreter
           |                                                |
           v                                                |
 Existing translation and specialization                    |
           |                                                |
           v                                                |
 Lumen codegen IR ---> native backend or LLVM ---> AOT code  |
                                                    |       |
                                                    v       v
                                        selected runtime services
                                                    |
                                        heap and host imports
```

The diagram shows the proposed sharing boundary. Frontends can keep their
existing translation routes. Lumen already has register bytecode and
target-neutral codegen IR. They serve different purposes. Keep language
metadata and portable execution state available where a backend needs
them. Treat LLVM IR as compiler output. Never require a device to reconstruct
a language function, object graph or reload point from LLVM IR.

### How the compiler chooses a path

1. **Specialize when proven safe.** Keep arithmetic, direct calls, scalar
   replacement and proven bounds checks in the existing native path.
   A function that needs no services keeps its existing C signature.
2. **Use a managed helper when semantics require one.** Record the service,
   argument ownership, result representation and effects at the call site.
   Emit a direct helper call when the target provides it.
3. **Use a declared fallback only when the profile permits it.** For the
   first mixed implementation choose the entire function at entry. Do not
   restart a function after it has already mutated state. Mid-function
   transfers require a later design for reconstructing frames and live roots.
4. **Otherwise fail the build with a specific diagnostic.** Identify the
   function, source location or instruction offset, missing operation,
   required service and selected target profile. Never silently omit a
   production function because the exploratory test runner permits skips.

For example, `a[i] += x` on a proven dense numeric buffer may become a
checked load, arithmetic and a store. A JavaScript array with a hole or
accessor may require property lookup and user code. A Python subscript may
invoke a special method. An array has element type and bounds rules.
Share storage and checked primitives where the contracts agree. Preserve
each language's evaluation order, exceptions and visible side effects.

## LLVM builds for each console

### From source to image

```text
 frontends ---> one target-neutral module per program ---> target object
                                                             |
 runtime archive (Rust, same target and float ABI) --------> native module
                                                             |
 test harness and SDK startup ---------------------------> test image
```

Keep all generated code, helpers and managed references inside the native
module. PSP, N64 and Mega Drive already link that module separately, because
its calling convention or memory routines differ from the SDK's. Only the
host ABI bridge crosses that border. The PSP and N64 bridges export fixed
test entry points, so each needs a general form for arbitrary program exports.

### Toolchain rules

* **Pick the object emitter per target.** The LLVM 22.1 Windows build
  used for these checks has no PowerPC, MIPS or M68k backend. Seven of the
  eleven consoles need one of them. The builder already falls back to llvmlite for PowerPC and MIPS.
  Mega Drive uses `llc-24`. The CLI [target list](../crates/lumen-llvm/src/target.rs)
  also omits M68k, so it cannot use an LLVM library that has it.
* **Hand over bitcode.** CI exports with LLVM 18.1 on most jobs, emits with
  llvmlite (LLVM 22) and uses LLVM 24 for Mega Drive. These steps exchange
  textual IR. LLVM [promises to read old bitcode](https://llvm.org/docs/DeveloperPolicy.html#ir-backwards-compatibility)
  and makes no such promise for text. Use bitcode and only move to an equal
  or newer version. Keep text for inspection.
* **Optimize for the real target.** Target-neutral modules are optimized
  without a CPU model, and the fallback emitter runs no further IR passes.
  Set the target and data layout, then run the size or speed pipeline.
* **Treat M68k as experimental.** LLVM labels it so. The build skips one code
  generation pass that can reorder saved fields. Pin the exact snapshot and
  rerun the CPU and emulator suites for each update.
* **Keep one target description.** Triple, CPU, features, float ABI, slab size,
  emitter, linker quirks and emulator currently live in several Python files
  and JSON specs. Move them to one data file that the CLI and tests both read.
* **Choose ARM or Thumb deliberately.** GBA and DS code in slow memory usually
  favors Thumb, and hot loops favor ARM code in fast RAM. Add a placement
  option per function once a profile shows the need.

### Runtime archive constraints

The archive already builds for every console without `std`. New helpers must
respect the same limits.

* Several target specs allow no atomic operations. Use `Cell` and `Rc` style
  state. `Arc`, atomics and thread-local storage are unavailable there.
* The original `lumen-vm` configuration without `runtime` still pulled in
  `alloc`, heap, collection and values. Gate these dependencies explicitly.
  Separate hosted dependencies from shared string, table and numeric code
  before enabling those modules for managed AOT.
* The archive is compiled by rustc's LLVM and the program by another version.
  Exchange objects through the C ABI. Do not rely on LTO between them unless
  one LLVM version reads both.

### Unwinding

`nounwind` is a promise to LLVM. If an exception unwinds through a function
that has it, the behavior is [undefined](https://llvm.org/docs/LangRef.html#function-attributes).
Returning errors as [status values](#exceptions-without-a-platform-unwinder)
does not prove the promise, because a callee can still unwind.

* Mark a generated function only when every function it can reach is known not
  to unwind. LLVM can infer this inside a module. It cannot see into imports.
* Mark a runtime helper when it is built with `panic = "abort"` and everything
  it calls meets the same rule, including the allocator and panic hooks.
* Treat platform imports, callbacks and indirect calls as able to unwind by
  default. An adapter may declare a C function nonunwinding. A C++ function
  needs a wrapper that catches everything first.
* Leave hosted VM modules unchanged. Their helpers follow other rules.

Functions without the attribute keep their ARM unwind reference. Resolve it in
the runtime archive with a handler that stops the program, or discard the
unwind sections in the linker script. Check the link map for an SDK unwinder.

### Math functions

Provide math from one `no_std` implementation in the runtime archive.
`lumen-common` already depends on the pure Rust `libm` crate. This avoids
different results from eleven SDK libraries and satisfies the linker check on
PSP, N64 and Mega Drive that rejects unresolved symbols. Hide the symbols from
the SDK. Compare against the hosted reference, including remainder, power and
trigonometric functions, and document any permitted difference. Keep fast-math
and fused multiply-add off unless the source asks for them.

### Source lines for crashes

Bytecode prototypes already map each instruction to a source line. The shared
IR drops that information, so LLVM never sees it.

1. Add an optional source position to IR instructions. Preserve it through
   Lumen's optimizer, and keep the caller's position for inlined code.
2. Emit LLVM line tables and keep them in an unstripped development ELF.
   Strip the shipped image and give both the same build ID.
3. On a trap, uncaught exception or CPU fault, show the code, program counter,
   return address and build ID on screen and in the log.
4. Add a host command that turns those values into file, line and function.
   PSP, Vita and Wii U images can be relocated, so also report the load base.

Check that line tables survive the separate M68k and llvmlite routes. If one
loses them, emit a small address-to-line file from the same IR positions.

### Numbers on CPUs without double hardware

Numbers in JavaScript, Lua, Luau and Python probes are `double`. Six consoles
therefore run every addition through a software routine.

1. Narrow to 32-bit integers where the compiler proves the range and the
   result, for example loop counters and JavaScript bitwise expressions.
2. Let a declared type request `i32` or `float` in languages that have one.
   Reject the build if a conversion would change the language's result.
3. Report remaining software `double` operations per function, so a developer
   can identify expensive operations.

Do not switch a language's numbers to `float` as a target option. The same
source would compute different results on different consoles.

## Whole programs

### Entry points and state

The host selects entry points and owns any event loop. Programs can export
ordinary functions or run once. Ember maps its script lifecycle to those
exports. A test host can invoke them repeatedly to check state changes.

* Give the host one start function. It runs what the entry program requires at
  startup, in the [order its language defines](#initialization-order). Lazy
  initialization stays lazy.
* Place module variables in static storage owned by the module. Use
  constant initializers where possible. A variable that holds a reference is
  a counted root and must be released at shutdown.
* Compile many exports in one invocation.
* Limit stack use. Report the worst case for the closed call graph, and require
  a declared depth for recursion. Interrupt handlers and SDK callbacks may run
  on the same stack.

### Initialization order

Do not merge all initializers into one block. When they run, and what happens
when one fails, is visible to the program.

| Language | Rule to preserve |
|---|---|
| JavaScript and TypeScript | Modules run in dependency order, including cycles. Reading a binding before its initialization throws. A failed module stays failed. Top-level `await` can suspend. |
| Python | A module body runs at its first import, which can be inside a function. A cycle can see a partly initialized module. A failed import can be retried. |
| Lua and Luau | The chunk runs from top to bottom. A required module runs at its first `require`. |
| GDScript, Pascal | Follow the order of the hosted compiler, including static variables and unit sections. |

Guard each lazy initializer with a state of *not started*, *running*, *done* or
*failed*. Remove the guard, or run the initializer at build time, only when the
compiler proves that nobody can observe the difference. Return a startup failure to
the host as a status with the language's error.

### Typed host imports

Use [`lumen-bind`](bind.md) to describe native signatures and evaluate a
freestanding C host that derives symbols and signatures from declarations.
Start with scalars, then add borrowed byte ranges. Emit calls to named symbols
and identify missing imports at link time. Declare callback, ownership and
unwind rules. Forbid collector polls inside interrupts. Ember supplies the
actual engine bindings using its versioned ABI.

### Console test fixtures

Keep console-specific startup and probes under `examples/console-gc`. Each
probe must check a named compiler or runtime property and report a result.
Use a deterministic SDK call or a local stub for import tests. A small draw,
button or sound check is appropriate only where it exercises a specific
boundary. Automated checks must not depend on a person watching or playing.
Use scratch data for storage probes. Do not define a shared game service
interface, ship these fixtures as libraries or make Ember depend on them.

The following SDK notes identify conditions that can affect a test.

| Console | SDK | Existing example | Check first |
|---|---|---|---|
| DS | BlocksDS | [nds.c](../examples/console-gc/nds.c) | The example uses the minimal ARM7 core. Verify the fixture boots with that core. |
| GBA | libgba | [handheld.c](../examples/console-gc/handheld.c) | Timers 0 and 1 are used by the benchmark. Sound needs a timer and DMA. |
| 3DS | libctru | [handheld.c](../examples/console-gc/handheld.c) | Linear memory for graphics buffers is separate from the normal heap. |
| PSP | PSPSDK | [handheld.c](../examples/console-gc/handheld.c) | Calls from the fixture to the SDK also cross the ABI bridge. |
| Vita | VitaSDK | [handheld.c](../examples/console-gc/handheld.c) | Module imports and the sample title ID. |
| GameCube, Wii | libogc | [ogc.c](../examples/console-gc/ogc.c) | Separate controller libraries and, on Wii, two memory regions. |
| Wii U | wut | [wiiu.c](../examples/console-gc/wiiu.c) | Application lifecycle events from the system. |
| PlayStation | PSn00bSDK | [mips.c](../examples/console-gc/mips.c) | Video and sound memory are separate from the 2 MiB of main RAM. |
| Nintendo 64 | libdragon | [mips.c](../examples/console-gc/mips.c) | Bridge in both directions. Cache management for DMA buffers. |
| Mega Drive | SGDK | [md.c](../examples/console-gc/md.c) | Sprite and palette limits. SGDK's own memory use in 64 KiB. |

Start on DS and GameCube to cover different byte orders and SDKs. Extend
the same checks to the other targets. Keep target-specific setup local to
each fixture and share only test infrastructure.

### Compiler outputs and test images

One compiler invocation should accept multiple exports and emit the target
object, runtime requirements and source locations. Keep SDK discovery,
test linking, image creation and size reports in the test harness. Retain
separate prepare and emit stages for CI on different machines. Ember owns
the production build command and resolves its own game and SDK dependencies.

## Runtime profiles and linkage

These names describe proposed configurations. They are not existing CLI
flags. A product chooses one heap geometry and a set of services at build
time. Reload policy is a separate choice.

| Profile | Included | Typical use |
|---|---|---|
| Minimal AOT | Current native entry points, platform glue, optional small heap and collector | Fixed numeric kernels, record updates, console test fixtures |
| Managed AOT | Minimal services plus the operations reachable from compiled application code | Objects, arrays, exceptions and selected built-ins without an interpreter |
| Managed AOT with bytecode | Managed services, compact interpreter, package reader and bounded frame storage | Development reload or explicitly selected late-bound scripts |
| Hosted | Existing VM, full language infrastructure, optional JIT and host APIs | Desktop execution, conformance testing and reference behavior |

### One runtime crate

The standalone initialization guard, trap reporting and math exports now
live in [`lumen-vm`](../crates/lumen-vm/Cargo.toml). See the
[migration log](portable-runtime-progress.md#one-vm-crate).
Preserve the C symbol names, calling conventions and initialization behavior.
Keep ABI wrappers thin. Share the underlying implementation with hosted
execution wherever the semantics match. Language adapters retain their own
initialization order, failure policy and exception mapping.

Use additive Cargo features and Rust `#[cfg]` gates on modules, exports and
dependencies. Keep `runtime` as the default hosted bundle. The other names
below describe proposed feature groups. Reuse existing flags where possible.

| Consumer | Required capabilities | Dependency boundary |
|---|---|---|
| Numeric AOT | Disable defaults. Select `aot-init`, `aot-traps` and `aot-math` independently. | Works with `core` alone unless math is selected, which adds only `libm`. No allocator, heap, GC or OS. |
| Managed AOT | Disable defaults. Enable allocation and the VM services the module uses. Preserve `gc-embedded` and `gc-minimal` presets. | Reuse the VM heap, collector, values and containers without pulling in the interpreter, JIT or compiler. |
| Portable bytecode | Enable interpreter support on top of required managed services. | No implicit JIT, OS or LLVM dependency. |
| Hosted | Preserve the default feature set and existing host APIs. | Share runtime primitives with AOT. Keep compiler and host dependencies behind their respective gates. |

Maintain one implementation of each heap, collector, value representation,
string, array, table and initialization primitive. If a hosted dependency
blocks reuse, isolate that dependency behind a feature or host hook. Do not
copy the implementation into an AOT module, language adapter or test fixture.

Consumers that need the heap must select `heap` or a GC preset explicitly
when defaults are off. Keep the console fixture's separate Cargo workspace
on the same VM implementation. Keep console examples test-only.

Validate each profile in isolation because another dependency can enable
additional features in the same build. Check the resolved dependencies and
final link map for unwanted services and duplicate exports. Exercise the
existing hosted defaults, allocator-free numeric fixtures with and without
math, and both embedded GC presets. Compare symbols, behavior and size with
the baseline. Record the results in the implementation log.

### Workspace feature plan

The [repository rules](../AGENTS.md) apply to every capability. Preserve
the default experience through feature bundles. A minimal consumer should
pay only for what its selected features require. Check both the compiler
running on the build machine and the libraries linked into the target.

| Work package | Change | Acceptance criteria |
|---|---|---|
| CLI and REPL | Make each language optional, including JS. Gate commands, imports, registration, debugger adapters, JS bundling, REPL and host dependencies together. | A `lumen-cli` build with defaults off and only `luau` runs a Luau fixture without building JS, Node, Web, HTML, fonts or other language frontends. Repeat for each frontend with its own fixture. |
| Hosted extensions | Independently gate Node, Web, streams, DOM, image, text, fonts, timers and optional services. Propagate flags through host, runtime, CLI and executable wrappers. | The minimal host omits unused extensions. Enabling one pulls in only documented prerequisites. Full defaults retain all existing behavior. |
| Execution and code generation | Separate interpreter, JIT, native code generation and LLVM requirements. Audit the JS → VM feature path and optional build scripts. | Interpreter-only execution does not enable JIT codegen. AOT compiler dependencies stay off the target. An LLVM-free selection requires no LLVM tooling. |
| Shared JS behavior | Consolidate string literal escaping in AOT, CLI and runtime. Reconcile CommonJS export discovery in the bundler and runtime, including property definitions and object exports. | One implementation per operation. The same fixtures produce matching exports and escaping under bundling and hosted execution. |
| Generated resources | Generate the shared Performance Timeline snapshot once per compatible build configuration in its owning layer. Reuse it from Web and HTML bindings. | Both consumers share the artifact. Disabling precompilation skips its build dependencies and preserves the intended source path. |
| Adapter review | Compare binding protocol metadata with Python slot rules and inspect repeated frontend conversion code. Keep browser streams and timers independently selectable. | Share identical metadata and mechanisms. Preserve language-specific slot errors, value tags and ownership. Retain separate crates where they serve distinct consumers or build products. |

Use optional dependencies with defaults disabled and weak forwarding such as
`lumen-node?/jit` where a feature should configure an already selected extension.
Audit normal, build and target-specific dependencies, including paths through
the REPL and examples. Linker removal alone cannot save compilation time.

Add isolated CI coverage for each single-language CLI, minimal host, numeric
and managed AOT, interpreter-only execution and full defaults. Check selected
features, absent dependencies, exported symbols and representative behavior.
Keep broad compatibility matrices at integration milestones. Record which
profiles have actually run in the implementation log.

### Keeping the linked image small

Follow the [AOT code and data sharing plan](aot-deduplication.md) for
reachability, safe body sharing, immutable data and per-target evidence.

* Generate a per-module list of required services. Compute its transitive
  closure across calls, type descriptors, destructors and language adapters.
  Include declared requirements of any permitted bytecode updates.
* Put helpers and their read-only tables in independently discardable
  sections. Prefer direct references for static builds. A global table of
  every helper, even if indexed only once, can keep the entire runtime alive.
* Keep host-only code behind build features. Check the final link map for
  parser, LLVM, executable-memory, OS, formatting and unused language library
  dependencies. Measure builds with and without LTO and section collection.
* Use one allocation and collection policy per executable. Track which
  instantiations of generic Rust code survive linking. Sharing source does
  not guarantee sharing machine code.
* Bound metadata explicitly. A class name table, generic instantiations,
  exception descriptions or Unicode data can cost more than the helper that
  references them. Use compact IDs and emit only reachable metadata where
  the selected language semantics allow it.

A closed release can discard unreachable functions. A reloadable build must
retain the declared update surface. If a patch needs a service that was
stripped, the loader must reject it and leave the installed program running.
A new native image can expand the available service set.

## Managed ABI and ownership

Start with an internal, versioned C-compatible interface shared by the
compiler and the freestanding build. Publish a stable embedding ABI only
after the prototype works on multiple architectures. The following sketch
illustrates the contract. None of these symbols is an existing API. The
[pointer width gap](#gaps-in-the-llvm-path) must be closed before generated
code can call any of them.

```c
typedef struct LumenContext LumenContext;
typedef struct LumenHandle LumenHandle;
typedef uint32_t LumenStatus;

/* The caller provides one empty result slot. */
LumenStatus lumen_v1_array_new_f64(
    LumenContext *ctx, uint32_t length, LumenHandle **out_owned);

LumenStatus lumen_v1_array_get_f64(
    LumenContext *ctx, const LumenHandle *borrowed, uint32_t index,
    double *out_value);

LumenStatus lumen_v1_array_set_f64(
    LumenContext *ctx, LumenHandle *borrowed, uint32_t index, double value);

void lumen_v1_release(LumenContext *ctx, LumenHandle *owned);
```

`LumenContext` supplies the current execution's heap access, limits,
pending exception and platform hooks. Keep per-call state distinct from
module constants and shared immutable metadata. Begin single-threaded on
one console CPU. Follow the [parallel execution design](parallelism.md)
before sharing any mutable state across workers.

| Contract | Required behavior |
|---|---|
| Value layout | Use fixed-width scalar types and opaque target-local references. Keep Rust enums, host VM frames and raw pointers out of serialized packages. |
| Return values | Return one status or scalar. Pass further results through a pointer to caller storage. LLVM's multi-value returns do not follow the C convention on every target. |
| Result | On success initialize the result exactly once. On failure leave the output empty and set the specified status. Define exception, resource exhaustion and unsupported-operation outcomes separately. |
| Ownership | A newly returned handle owns one strong reference. A borrow cannot outlive its owner. Copying an owner retains it. Moving an owner invalidates the old slot. |
| Replacement | Retain the incoming reference before releasing the outgoing reference, including self-assignment. Report heap edges exactly once to the collector. |
| Safe points | Every live reference across allocation, reentrancy, suspension or a collection poll has an explicit owner. End temporary borrows before a call that can invalidate them. |
| Target compatibility | Check ABI version, pointer width, byte order, alignment, calling convention, float ABI, value representation and layout fingerprints before linking or loading. |

Use the [existing ownership rules](console-gc.md#llvm-ownership-contract).
A machine register containing a pointer does not supply an owning count.
Use the current nonmoving boxes and compact collector for the first slice.
Do not add a second collector to accommodate compiled code.

### Effects and optimization

Maintain one helper description consumed by lowering, runtime bindings and
tests. For each helper record argument and result types, ownership transfer,
memory reads and writes, allocation, possible callbacks, throws, suspension
and collection polls. An unknown effect requires conservative treatment.

Preserve order across retains, releases, stores, checks and polls. A release
can run destruction logic. A callback can change the object a guard relied
on. Only attach LLVM attributes such as `readonly` or `nounwind` when the
whole helper contract justifies them. Test optimized and unoptimized builds
against the same ownership and exception traces.

The managed LLVM backend tracks the value in a machine register separately
from ownership of the corresponding frame slot. A dead value can still own
a reference. A scalar overwrite skips cleanup only with a proof for every
incoming edge or a successful tag guard. Re-entry from general code checks
the affected slots, including dead temporaries. Clearing a non-owning slot
requires a nil store only if the program, a handler or a debugger can read it.
The compiler follows ownership through copies and last-use moves. A join
keeps any owner that can arrive there. Handlers and alternate entries
assume every slot may be occupied. Adjacent dead slots and the tail of
a returning frame share one routine that releases in register order.

The same backend specializes increments, arithmetic and bitwise operations
according to the operand tags and the instruction's language rules. Checked
overflow, integer promotion and unsupported shift counts resume at the
original instruction. Dense table access can keep the index and value in
machine registers when the element is present and the tags match. An append,
a hole or replacing a reference still goes through the general code.
For truncating remainder, whole doubles of either sign through magnitude
`2^53` can use integer arithmetic after a nonzero divisor check. An exact
multiple retains the dividend's signed zero. Floor remainder follows the
language's separate rounding rule.
The shared optimizer can keep a floating-point loop counter in an integer
register if the start, step and bound are exact signed 32-bit integers.
Every path back to the loop header must pass a bound that also keeps the
last increment in range. A negative zero start stays in floating point.
Exits recover the original double value, including on an early return.

With `aot-bigint`, a nonnegative arbitrary integer up to `u64::MAX` fits
in a register word. Languages with a distinct integer type keep its tag
even at zero. Languages that promote on overflow use an ordinary signed
integer again whenever the result fits. A compact constant has its own
image tag so runtimes without support reject it at load time. Wide and
negative values keep the arbitrary-precision implementation. Only a
verified unsigned width conversion can discard the high bits of an
intermediate result, and every copy of that result must die there.

The numeric call path can hold a single writable global in a register
through a leaf function. It verifies the current function, the cell
and any native bindings, then commits the cell on a successful return.
A guard failure runs the ordinary function with the original state.

On 64-bit targets, the `aot-buffer` runtime can expose a mutable typed view
to compiled code. Indexed operations check the view kind, integer index and
current backing allocation. The fast path reads 8-, 16- and 32-bit integers
and 32- and 64-bit floats. It writes doubles and handles wrapping stores on
lenient views. Checked narrowing, negative indices relative to the end,
clamped bytes, released views and read-only views retain the runtime path.
An older runtime that exposes no such view also takes that path.

Typed backing storage is external to the GC slab. Its per-allocation
element limit equals the context slab budget in bytes. Byte buffers
use a width of one. A typed allocation checks the product of the count
and element width against the allocator and the 32-bit byte index range,
then reserves fallibly. A view's cached length lookup guards its own
fields and prototype, and reads the current extent on every hit.

For private value iterators the frame can own the view and position.
Each step observes writes through aliases. Numeric predicates and
reductions may borrow the span for the whole traversal when the callbacks
can only read checked numeric inputs. This includes a single-use,
unprimed generator followed immediately by an ordered reduction.
These scans run in separate numeric functions so a large caller does
not prevent LLVM from optimizing the callback loop. Predicate scans
stop at the first deciding element. A rejected element leaves the
accumulator unchanged, including the sign of zero.
Generators still require `aot-fiber`. The original generator is available
when the consumer changes. Escaping iterators and callbacks with effects
use the ordinary runtime. These checks use the same shared IR and
language rules as numeric calls, without adding a frontend dependency.

Straight-line loops with a unit step and invariant bounds can check the
entire range of double-precision accesses before the first store. The
compiler's optional `llvm-loop-simd` feature, which enables `llvm`, lets
supported targets process two doubles together when each written range is
identical to or disjoint from every other accessed range. Short element
expressions can update eight doubles per backedge. Shifted overlap,
loop-carried reductions and dependent reads preserve scalar order.
Strided fills check the range and stride before writing. A conditional
update may evaluate both arms only after proving both free of effects.
On a miss it retries the iteration before its first write. This adds no
SIMD dependency to the target runtime. The standalone programs
`numeric_slot_reuse.js`, `big_integer_words.js`, `integer_promotion.py`,
`packed_numeric_views.js`, `packed_ranges.js`, `stream_reductions.js`
and `packed_numeric_views.py` exercise these paths
in the console acceptance suite. Python array stores use the view's range
error flag to raise `OverflowError` on an out-of-range integer. Other strict
views keep their existing error type.

### Example of a complete call

For a fixed numeric array, compile a function that creates two elements,
stores the inputs, adds them and returns the first element after mutation.

1. Allocate through the context. On refusal, propagate the resource status
   with no live array handle.
2. Keep the returned owner alive through initialization, stores and reads.
   Validate index and element representation before mutation.
3. If an operation fails, preserve any pending exception, release the
   partially initialized array and propagate the status.
4. On success copy the scalar result, release the array and return success.
5. Poll at the next legal safe point. Verify that no unreachable allocation
   survives the next full collection.

Include a separate test that passes the array to an opaque observer and
forces a collection between stores. A compiler may eliminate the allocation
in a purely local example. Check the allocation counter and emitted helper
references to prove the managed path really ran.

## Language services

| Service | Shared mechanism | Language-specific work and first boundary |
|---|---|---|
| Objects and fields | Type descriptors, storage, edge tracing, checked field access | Begin with sealed layouts. Add prototypes, descriptors, metamethods and user-defined setters only with the relevant adapter. |
| Arrays and tables | Dense storage, length, bounds checks, capacity limits | Preserve holes, negative indices, key equality, iteration order and element type checks where applicable. |
| Strings | Reuse the shared string storage and hashing where compatible | Specify indexing units, comparison and conversion. Test a non-BMP character, embedded zero and empty input. |
| Calls and closures | Function identity, signature, environment handle and invocation | Keep receiver binding, mutable captures, default arguments and language calling rules in adapters. |
| Virtual and interface dispatch | Type ID, method slot, guarded lookup and invalidation | Start with a preallocated receiver. Add construction separately so the test identifies the failing operation. |
| Exceptions | Explicit outcome, owned exception and cleanup edges | Preserve catch matching, rethrow, finally blocks and language-specific exception values. |
| Async and generators | Suspended frame, roots, resume entry and cancellation | Preserve each language's ordering and cleanup. See [Async, generators and coroutines](#async-generators-and-coroutines). |

Shared helpers do not imply that references can freely cross languages.
Start with the explicit scalar and record bindings already used by the
mixed-language game. A future managed boundary needs a declared conversion,
identity and lifetime policy for each exposed type. A shared heap alone
does not make a Lua table a JavaScript object.

### Exceptions without a platform unwinder

Use explicit status propagation as the first portable implementation.
Ordinary proven nonthrowing functions retain direct returns. A potentially
throwing call branches to its continuation or to the nearest cleanup block.
An uncaught exception returns through the managed ABI to the caller. Never
let a Rust panic or foreign unwind cross a console SDK boundary.

For `try { return f(x); } catch (e) { return g(e); } finally { close(); }`,
the compiler must preserve the pending return or throw while `close` runs.
If `g` throws, run cleanup once and propagate the new exception. If cleanup
itself throws, use the language's precedence and chaining rules. Preserve
ownership on every exit. A failing allocation during exception construction
needs a bounded emergency path that does not allocate recursively.

The first supported subset should include a local throw, a throw across
two compiled calls, nested handlers, rethrow and cleanup on both normal and
exceptional exits. Add native-to-bytecode crossings only when both sides
implement the same status and ownership protocol. Measure code growth on
the nonthrowing path before considering target-specific unwinding.

### Async, generators and coroutines

Programs need suspension on a single CPU core, for example to wait two seconds
or for a load to finish. It does not depend on threads. It does depend on
managed objects, closures and exceptions, so it follows phase 6.

A pause can end in two different places. Keep them apart.

**Asynchronous return.** The function pauses and its caller carries on. Calling
a JavaScript async function runs it up to its first `await`, then returns a
promise to the caller as an ordinary successful result. Nothing propagates
further. A generator is similar. `yield` hands a value to the code that asked
for the next one, as a normal return.

**Coroutine suspension.** The whole call chain up to the coroutine's start
pauses together, and no function in between returns a value. A Lua `yield`
inside nested calls works this way. Lumen's hosted JIT already hands this kind
up through compiled callers [like an exception](lumen-vm.md).

Both use the same building block.

1. A function that can pause gets a resume entry and a counted heap frame for
   its live values and position.
2. For an asynchronous return, the function creates its promise, task or
   generator object, links the frame to it and returns that object with a
   success status. The scheduler or the next request resumes the frame directly.
3. For coroutine suspension, the function returns a *suspended* status. Each
   caller saves its own frame, links it and returns the same status, up to the
   resume call. That call is the boundary and returns normally to its caller.
   Resuming starts at the innermost frame and passes results outward.
4. Only callers inside a coroutine need step 3. Functions that cannot pause
   keep their normal signature and cost. In Lua an indirect call counts as able
   to suspend unless the target is known.

Lower this in Lumen. The collector must trace every reference in a suspended
frame, and LLVM's coroutine frames do not describe them.

| Source | Kind | Notes |
|---|---|---|
| JavaScript and TypeScript async functions | Asynchronous return | The caller gets a promise at once, even if the function finishes without waiting. Continuations run as promise jobs, never inside the call that resolves the promise. |
| JavaScript and Python generators | Asynchronous return to the requester | Preserve delegation with `yield*` and `yield from`, and early close with `finally`. |
| Python `async def` | Coroutine chain through `await` | The call creates a coroutine object and runs nothing. `await` passes the pause outward to the task that drives it. Support `send`, `throw` and `close`. |
| GDScript `await` | Asynchronous return | The caller continues unless it also uses `await`. Resume from a signal or timer. |
| Lua and Luau coroutines | Coroutine suspension at any call depth | The hardest case. Nearly every indirect call can suspend, so measure the code growth. |
| Pascal | None | No work needed. |

If the Lua code growth is too large, compare it with a separate small stack
per coroutine. That needs context-switch code for each CPU and a fixed stack
reservation, which is expensive on Mega Drive and GBA.

Rules for the first version:

* Expose a host-driven poll and resume interface. The host chooses when to
  poll and how much work to request. Yield only where language rules permit.
  Drain JavaScript promise jobs at the required microtask checkpoint.

* Borrowed pointers and stack addresses cannot live across a suspension.
* Dropping a suspended frame releases its values. It runs language cleanup
  where the language requires it.
* An error that nobody awaits is reported through the crash path.
* Count suspended frames in the memory budget and give them a limit.

Threads are a separate topic. The [parallel execution design](parallelism.md)
gives each worker its own heap and passes messages. When a worker finishes a
job, its message makes the waiting function ready on the thread that owns it.
Async therefore comes first and works on every console. Workers only help on
consoles with more than one CPU core available to the program.

## Language coverage targets

*Full AOT* needs a finish line per language. Each language gets a checked-in
manifest over its existing suite. It pins the suite's revision and the full
list of tests, so that a removed or renamed test cannot go unnoticed. Every
test has one classification.

* **Required.** Must pass natively on every console assigned to the test.
* **Excluded.** Needs a feature that a closed console build gives up. The
  compiler must report it. The manifest names the reason and the review that
  accepted it.
* **Not yet.** Known missing work.

The classification is the goal. The result of a run is recorded separately. A
language is complete for a release when all of the following hold.

* Every required test was run and passed on each console assigned to it. A skip,
  timeout or missing result counts as a failure.
* No test is *not yet* or unclassified.
* Each exclusion was reviewed, and its build produces the expected diagnostic.
* The list of tests matches the pinned inventory. Updating the suite means
  classifying the new tests first.

Moving a test from required to excluded needs its own review. Report the
number of exclusions next to every pass count.

| Language | First usable set | Reference suite | Expected exclusions |
|---|---|---|---|
| JavaScript and TypeScript | Objects, classes, arrays, strings, closures, exceptions, `Math`, `Map`, `Set`, JSON, promises and generators | [Test262](../crates/test262-runner) | `eval`, the `Function` constructor, imports unknown at build time |
| Python | Built-in containers, classes, exceptions, generators, `math`, `random` and a chosen list of modules | [Corpus](languages/python.md#conformance) and CPython's tests | `exec`, `eval`, runtime imports, C extension modules |
| Lua and Luau | Tables, metatables, closures, coroutines, `string`, `table`, `math` | [Upstream scripts](languages/luau.md#conformance) | `loadstring` and host-only test functions |
| GDScript | Built-in types, arrays, dictionaries, classes, signals and `await` | [Conformance tests](../crates/lumen-gdscript/tests/conformance.rs) | Scripts loaded at run time, engine node APIs without an adapter |
| Pascal | Records, strings, arrays, classes, exceptions | [Script tests](../crates/lumen-pascal/tests/scripts.rs) | Imports from Windows libraries |

Review these lists with representative programs per language before fixing them.

Assign every required test to one fast little-endian and one fast big-endian
console. Assign a smaller selection to each other console whose profile has the
needed services, because these suites are far too large for a Mega Drive or GBA
image. Record the selection in the manifest, so that shrinking it is visible.

## Packed bytecode and hot reload

Here *packed bytecode* means a bounded package of executable Lumen bytecode,
constants and metadata that can accompany native code. A release may omit
it entirely. Reuse [existing section codecs, fingerprints and owned byte
ranges](aot.md#ownership-and-shared-formats) where they fit. Do not assume
that every desktop package can run on a parser-free target.

### Package requirements

* Record a module identity, format and ABI versions, language adapter
  version, required services, dependencies and entry signatures.
* Identify functions by a stable module-local ID plus module identity.
  Keep a separate version for each installed body. A content hash detects
  changes but cannot serve as the identity of a replaceable function.
* Describe captured values, object layouts, constant ownership, maximum
  frame size, stack depth policy and memory needed to stage the package.
* Validate section sizes, instruction boundaries, register and constant
  indices, control flow, handler ranges and supported extension opcodes
  before publication. Reject unsupported AST fallback on a parser-free
  target. Bound decompression and include its scratch space in the budget.
* Treat updates as trusted application code in the first developer build.
  A production distribution mechanism, verification of update origin and
  sandboxing are separate projects.

### Dispatch choices

| Fixed release | Reloadable development build |
|---|---|
| Direct calls and inlining within the closed image | Calls across replaceable boundaries use stable slots |
| Unreachable services and metadata can be removed | Keep the declared service set and layout metadata |
| No patch loader or interpreter required | Bytecode interpreter required for new portable function bodies |
| Changes normally require relinking | Compatible bodies can change at an explicit safe point |

A reloadable module can still inline private helpers when the whole module
is the replacement unit. If a compiled caller embeds a replaceable callee,
either replace all dependent callers together or prohibit that optimization.
A slot update cannot invalidate an already inlined copy.

### Replacement protocol

1. **Stage.** Parse the new package into bounded storage. Own its constants,
   captures, code and metadata without changing the live dispatch table.
2. **Check.** Compare function signatures, environment and object layouts,
   required services and available memory. Include old live frames, the new
   version and temporary buffers. Reject incompatible updates by default.
3. **Publish.** At a host-selected safe point with no outstanding unsafe
   borrows, replace the affected entries as a unit and invalidate dependent
   caches. A failed stage or compatibility check leaves every old entry live.
4. **Execute.** New calls use the new entry. Active and suspended calls
   retain the version and environment they entered with. For the first
   implementation, existing closures pin their original version. Document
   this behavior in the developer API.
5. **Retire.** Release old code, constants and captures after the last owner
   disappears. An indefinitely suspended coroutine can pin an old version.
   Refuse another update if the overlap budget would be exceeded.

Keep the first version conservative. Reject changes to a live state layout,
a closure capture type or a suspended frame shape. Ember owns reload triggers
and game-state migration. Rolling back dispatch cannot undo host side effects.

A DS test can replace a numeric function between calls and verify the new
result while a suspended call retains its old code. No JIT is required.

The [existing lifetime test](console-gc.md#development-builds-and-hot-reload)
already exercises replacement of a dispatch root during collection. It does
not implement a general package loader, frame migration or patch transport.

## Memory and performance on Nintendo DS

The original DS has [4 MiB of main RAM](https://blocksds.skylyrac.net/docs/internal/memory_map/).
The SDK, game code, assets, stacks and buffers also consume memory. A ROM
file size alone cannot tell us whether a scene fits.

### Measured baseline

These local ARM9 ELF measurements use `size` on the linked test executables.
They include SDK and application code. The rows are separate programs.

| DS image | Text (B) | Data (B) | BSS (B) | Sum (B) |
|---|---:|---:|---:|---:|
| GC negative control | 40,412 | 208 | 19,860 | 60,480 |
| Mixed-language game | 45,188 | 208 | 23,276 | 68,672 |
| Standalone feature probes | 51,672 | 208 | 24,984 | 76,864 |
| Language and Test262 batch 1 | 65,656 | 208 | 19,192 | 85,056 |
| Language and Test262 batch 2 | 194,052 | 208 | 21,864 | 216,124 |

The sums describe linked sections. Use the linker map to assign each
section to its actual memory region, count load-time copies and separate
test vectors from runtime code. The last row illustrates why a large test
image cannot stand in for the cost of the runtime.

The [existing DS CPU workloads](console-gc.md#reproduce-the-checks) use an
8 KiB slab, a 1,024-byte workspace and up to 4 KiB of other storage.
Peak requests were 9,520 bytes for Rust and 9,552 bytes for C in separate
runs. The fixed C arena and bookkeeping occupy 12,300 bytes in zero-initialized
storage. Do not count that reservation again as dynamic heap growth. These
figures describe the current workloads, not a future managed VM.

### Other small consoles

DS is a good first budget, but it does not cover the tightest machines.

* **Mega Drive** has 64 KiB of work RAM for everything. One 8 KiB slab and its
  bookkeeping already take 12,300 bytes. Code and constants stay in cartridge
  ROM, so code size matters less than writable data and stack. Keep it on the
  minimal profile until a managed fixture fits next to SGDK.
* **GBA** has 32 KiB of fast RAM and 256 KiB of slower RAM. Decide where the
  slab, stack and hot code live before measuring speed.
* **PlayStation** has 2 MiB and loads the program into RAM, so code size counts
  against the heap. The same applies to DS.

A feature can be available on ten consoles and refused on Mega Drive. Report
that as a build error for the selected profile, and show it in the matrix.

### Proposed design targets

Treat these as initial investigation thresholds. Do not turn them into
release gates until a reproducible measurement exists for each profile.

| Profile | Incremental linked code and read-only data | Measurement fixture |
|---|---:|---|
| Minimal AOT | ≤ 64 KiB | Numeric update, one scene, compact GC |
| Managed AOT | ≤ 256 KiB | Same scene plus an array, string, closure and caught exception |
| Managed AOT with bytecode | ≤ 512 KiB | Managed scene plus one replaceable module and interpreter |

For each row compare a matched SDK and application shell with and without
the selected Lumen services. Keep compiler, target, linker script, optimization
and fixtures fixed. Report the full linked image alongside the difference.
Track writable data and BSS separately. A developer image with a 512 KiB
code target has no implied entitlement to 512 KiB of heap.

Measure peak memory by region during startup, steady play, maximum live
scene, collection, scene teardown and reload. Include the following once
per allocation or reservation.

```text
resident image and static reservations
+ live dynamic storage outside those reservations
+ stack high-water marks and scheduler state
+ simultaneous load, decode and reload buffers
+ SDK and host allocations outside the image
+ explicit safety margin
```

Start with the existing proposal to test a 512 KiB dynamic allowance on
DS. Measure actual simultaneous peaks. Distinguish committed arena space
from the part that is in use. Record the longest synchronous collection
finish, probe execution time and worst reload pause on hardware. The
compact collector's incremental estimate does not bound its final pause.
No emulator timing alone should become a hardware guarantee.

## Implementation plan

See the [implementation log](portable-runtime-progress.md) for measured results and remaining checks.

### General-purpose standalone AOT

This work takes precedence over the original phase order. Compile ordinary,
unmodified programs in JavaScript, TypeScript, Lua, Luau, Python,
GDScript and Pascal Script. Use the same rule for every future frontend.
Standalone builds must run without a hosted VM, interpreter fallback or JIT.

1. **Start from real programs.** Select existing programs per language and
   representative Ember gameplay code where available. Keep game services
   in Ember. Record the first unsupported operation and group failures by
   underlying compiler or runtime limitation. Keep original inputs intact.
2. **Generalize managed lowering.** Audit narrow paths in storage, calls and
   suspension. Lower operations using type, layout, binding, control-flow and
   lifetime information. Support values flowing through branches, loops,
   calls, returns and escaping references. Reuse shared VM services through
   additive Cargo features. Preserve allocation-free numeric code.
3. **Extend values and collections.** Cover dynamic strings, concatenation,
   indexing, slicing, comparison, search and formatting with each language's
   encoding rules. Derive array, list, map, set and iterator behavior from
   element and key semantics, including nested values and references.
   Replace fixture-sized limits with checked target budgets where applicable.
4. **Compose whole programs.** Generalize construction, fields, generic
   instantiation, dispatch, closures, module initialization, exception
   propagation and suspension across calls. Preserve dynamic language
   semantics with shared runtime operations where static proof is insufficient.
   Diagnose genuinely unsupported operations at the source.
5. **Migrate and remove narrow paths.** As each mechanism lands, route all
   applicable frontends through it and retire redundant recognizers. Retain
   specialized code only when justified by semantics, ABI or a proven
   optimization with an equivalent general path. Never match a fixture,
   expected output or incidental instruction sequence to make a test pass.

For each capability, compare an unchanged program and independent variants
against the hosted reference. Vary types, data, control flow and call sites.
Include a composition case and negative cases that exercise real semantic
boundaries. Verify execution in the standalone image and inspect its linked
dependencies. Batch this evidence under the [validation cadence](#local-validation-cadence).

Track each language and operation as general, restricted (state the exact
restriction), unsupported, unverified or inapplicable with a reason. Keep
these separate from guest pass counts. Report remaining program blockers
and apply the existing [language release criteria](#language-coverage-targets).
One passing example cannot establish general support.

### Original milestones and dependencies

Apply the [workspace feature plan](#workspace-feature-plan) across phases.
Keep one owner for each shared manifest, helper and generated artifact.
Coordinate ABI changes before editing shared interfaces.

Each phase should produce a useful, independently testable change. Keep
the minimal build working and leave new services opt-in until their costs
are known.

| Phase | Deliverable | Exit criteria |
|---|---|---|
| 0. Baseline | Capture linked sections, tool versions, fixture inventory, host counters and runtime peaks in CI artifacts. | Repeat a clean build and explain any size variance. Keep the existing 37 exports passing on all 11 targets. |
| 1. Target contract | Pointer-typed imports, named helpers, `lumen_trap`, alignment, proven unwind attributes, function sections, one math library and a single target description. | A compiled function calls a C helper that takes pointers and returns a status on all 11 targets. A trap reports its code in the emulator. Aligned fields use word loads on DS. An import that may unwind leaves its caller without `nounwind`. |
| 2. Numeric programs | Resolved calls across frontends, module state, [language-ordered initialization](#initialization-order), typed imports, multi-export compilation and source line tables. | Classify all 25 candidates with evidence on all 11 targets or a reason to require managed services. Preserve the 37 passing probes. Verify stateful exports on DS and GameCube, initialization and failure against the host, and a forced trap against its source line. |
| 3. Console interoperability tests | [Test-only SDK fixtures](#console-test-fixtures), starting with DS and GameCube. | All 11 emulators boot the fixture, verify a typed SDK call and stateful result, and detect an injected failure. Repeat the smoke test on DS, PowerPC, MIPS and 68000 hardware. |
| 4. Managed array | Internal context and handle ABI, fallible allocation, checked access, ownership-aware lowering and one end-to-end array probe. | DS and big-endian GameCube pass success, bounds, collection and allocation-refusal tests. The minimal image has no references to unused helpers. |
| 5. Shared storage | `no_std` string and table cores, strings, record descriptors, managed field writes, rooted object creation and adapter-specific indexing. | Run differential tests per language. Prove cycle collection and self-assignment work. Extend the accepted probes to all targets. |
| 6. Calls and exceptions | Static and indirect managed calls, captures, cleanup edges and explicit exception status. | Test nested handlers, throws across calls, closure lifetime and a preallocated dispatch receiver. Confirm the scalar fast path remains direct. |
| 7. Async and generators | Asynchronous return, coroutine suspension, heap frames, resume entries, cancellation and host-driven polling with language-defined ordering. | Ordering matches the hosted reference per language, including a caller that continues before an async callee finishes. Collection during suspension, errors after resume, dropped frames and nested Lua yields pass. |
| 8. Language coverage | [Coverage manifests](#language-coverage-targets), built-ins and language-specific slow paths, one capability at a time. | Each capability has positive, negative and boundary cases and a measured cost. A language is done when it meets every [completion condition](#language-coverage-targets). |
| 9. Hardware validation | Runtime and ABI probes on physical devices with measured costs. | Record conformance, peak memory, stack, timing and GC pauses on all 11 consoles. Mark missing device results explicitly. |
| 10. Optional bytecode | Parser-free interpreter subset, entry dispatch, package validation and resource limits. | A mixed native/bytecode fixture boots on DS without a JIT. Missing capabilities fail before execution. Native-only builds still omit the interpreter. |
| 11. Optional reload | Versioned slots, publication at a host-selected safe point, retirement, compatibility checks and overlap accounting. Ember owns reload orchestration and game-state migration. | Repeated compatible reloads preserve state and recover memory. Incompatible, malformed and over-budget updates leave the old program usable. |

| Phase | Needs |
|---|---|
| 2 | 1 for typed host imports. Call resolution can start at once. |
| 3 | 2. Fixtures for different consoles can be built in parallel. |
| 4 | 1. Can run in parallel with 2 and 3. |
| 5, 6, 7 | Each needs the one before it. |
| 8 | Starts per language once its services exist. Continues through 9. |
| 9 | 3, 7 and 8. |
| 10, 11 | Optional. A closed program can run on every console without them. |

Phases 5 to 8 are outlines. Write a short design for each once the array
experiment has produced real sizes and timings.

### Likely code impact

| Area | Expected work |
|---|---|
| [VM core](../crates/lumen-vm/src/lib.rs), [heap](../crates/lumen-vm/src/heap.rs) and [collector](../crates/lumen-vm/src/collect/compact.rs) | Expose a narrow freestanding service surface. Audit setup, growth and failure paths. Reuse current ownership primitives. |
| [Bytecode translation](../crates/lumen-vm/src/bytecode/jit/translate.rs) and [LLVM exports](../crates/lumen-vm/src/bytecode/jit/llvm.rs) | Distinguish pure, helper-backed and unavailable operations. Preserve effects and exceptional edges. |
| [Codegen](../crates/lumen-llvm/src) | Reuse call and branch lowering. Add pointer-typed imports, named symbols, alignment, function attributes, sections and line tables. Add target ABI checks and test emitted symbols. Keep language policy above the backend. |
| [`lumen-common`](../crates/lumen-common/src/lib.rs) and the gated VM modules | Split `no_std + alloc` parts of the string, table, hashing and number formatting code. Check that each compiles for the targets without atomics. |
| [`lumen-bind`](bind.md) | Evaluate a freestanding C host for platform imports. |
| [Shared IR](../crates/lumen-codegen/src/ir.rs) | Carry source positions. Represent suspension points and resume entries, or lower them before this level. |
| [Coroutine contracts](../crates/lumen-vm/src/exec/coro.rs) | Reuse the resume and suspend states where they can build without `std`. |
| Console fixtures | Keep minimal startup, SDK probes and result reporting in the test harness. |
| Other frontends | Preserve target-independent metadata, expose precise failure reasons and select helpers with correct semantics. Avoid parser changes unless a fixture reveals a frontend defect. |
| [Packaging](aot.md) and [CLI](../crates/lumen-cli/src/llvm.rs) | Select profiles, resolve capabilities and describe compatibility. Extend existing formats only after reviewing their versioning contracts. |
| [Console harness](../examples/console-gc/TESTING.md) and [CI](../.github/workflows/consoles.yml) | Add feature probes, negative controls, size reports and per-target baselines. Keep SDK failures visible. |

### First pull requests

The following is the original bootstrap sequence. For current work follow
[general-purpose standalone AOT](#general-purpose-standalone-aot).

Land the target contract first, in two small changes.

1. Add pointer parameters to imported functions and give them names. Compile
   one function that calls a C helper with the shape of `lumen_v1_array_get_f64`.
   Check the received arguments on DS, GameCube, N64 and Mega Drive, which
   cover four calling conventions and both byte orders.
2. Define `lumen_trap`, carry alignment for record and kernel parameters, and
   add `nounwind` [where it is proven](#unwinding). Test the undefined symbols of each
   object against an allowed list. Include a four-byte-aligned `double`.

The managed array experiment follows.

1. Record a matched DS and GameCube scalar baseline with a link map and
   runtime allocation counters. Add an array probe that cannot be optimized
   away and a separate bounds-failure case.
2. Introduce the smallest private helper interface needed for those tests.
   Use one numeric element type, a fixed length and explicit ownership.
3. Route one frontend through it. A `double[]` array is a useful candidate
   because the element type and intended layout are explicit. Do not
   silently extend these semantics to arbitrary JavaScript arrays.
4. Compare the hosted reference result, standalone guest value, helper call
   count, peak bytes, live roots after cleanup and binary delta. Repeat with
   allocation refusal at every allocation point.
5. Decide whether to generalize the helper based on those results. Keep
   the public ABI, package format and hot reload out of this change.

## Verification and release policy

### Local validation cadence

Respect active holds on builds and tests. Group multiple related changes
and their regression cases, integrate worker edits and review the diff before
running any compiler or test command. Workers hand back changes for one
coordinator to validate. After the hold ends, run focused checks once per
substantial batch. Group fixes before rerunning affected cases. Coordinate
across chats to run one heavy command at a time with at most two build jobs
and one test thread by default. Reserve broad rebuilds, upstream suites,
benchmarks and emulator matrices for milestones or explicit requests.

### Evidence and CI

Use the [console runner instructions](../examples/console-gc/TESTING.md#standalone-aot-feature-probes)
for a local run. Archive the source fixture, compiler diagnostic, requested
services, target identity, link map, guest report and tool versions for
each experiment. The current workflow records only part of that inventory.

| Outcome | Meaning | CI policy |
|---|---|---|
| Passed | The exact guest reported success for all supplied inputs. | Preserve as a baseline once reviewed. |
| Failed | A guest returned a wrong result or violated an invariant. | Fail the job and retain the failing case and guest code. |
| Unsupported | A recognized compiler diagnostic rejected an exploratory probe. | Report the reason. A previously required export becoming unavailable is a regression. |
| Error | Compiler crash, unexpected diagnostic, SDK, link, launch or timeout failure. | Fail the affected job. Do not count unexecuted cases as passes. |
| Not tested | No fixture or no guest verdict. | Keep visible separately and inspect stage outcomes. |

For a new feature, test the hosted reference and forced native path with
the same input vectors. Disable fallback where it would hide a missing
lowering. Compare exceptions, mutations and lifetime events as well as
return values. Test both successful and failing operations, zero-length
inputs, numeric edge cases and exhausted budgets. Force collection during
callbacks and immediately before and after ownership transfers.

Use DS for tight RAM and software floating point, GameCube for big-endian
layout, Mega Drive for the 68000 backend, and the remaining emulators for
their actual SDK and ABI combinations. Replay GBA on ARM64 to check host
emulator portability. An ARM64 host still emulates the GBA guest processor.
Run all eleven platforms before promoting a portable capability.

### Hardware runs

Emulators can hide faults that matter here, such as unaligned accesses, MIPS
load-delay errors and stale caches. Their timing is not a hardware guarantee.

* **Phase 3.** Boot the interoperability fixture on one DS, one PowerPC, one MIPS and one
  68000 machine. This finds startup and alignment faults early.
* **Phases 5 to 8.** Repeat on those four machines before closing each phase.
* **Phase 9 and each runtime release.** Run all eleven consoles.

Record the model, SDK, loader, longest probe execution, longest collection pause, peak
memory and stack high-water mark. The on-screen result grid works without a
debug link. Mark consoles without a hardware run as emulator-only in the
matrix.

## Decisions still open

* **Pointer type in the shared IR.** A real pointer type would also serve the
  wasm32 backend, which uses `I32` addresses today. Marking import parameters
  is smaller. Start there, and revisit if address arithmetic in 64 bits shows
  up in console profiles.
* **Closed-world rules.** Confirm the [expected exclusions](#language-coverage-targets)
  per language. Decide whether a program may replace built-ins such as
  `Math.abs`, which blocks direct compilation of calls to them.
* **Coroutine cost.** Is code growth from resumable functions acceptable for
  Lua, or does it need separate stacks on the larger consoles?
* **Handle representation.** Compare opaque pointers and indexed handles
  for size, stale-reference detection and lookup cost. Keep this choice
  private until tested on 32-bit and 64-bit targets.
* **Interpreter scope.** Which extension opcodes can execute without the
  full language crate? Inventory them per program before promising arbitrary
  downloadable scripts.
* **Reload scope.** Is function-level replacement worth the cost over
  whole-module replacement? Measure both with live closures and suspended
  frames before committing to an update format.
* **Hardware budgets.** Which runtime costs are reproducible across devices?
  Calibrate regression thresholds against matched fixtures. Ember sets its
  own game memory and frame-time limits.

The first decision point is whether one C helper call works on all eleven
targets. The second is the managed array experiment. If a single
checked operation drags in the hosted VM, exceeds the agreed footprint or
cannot keep its roots correct under optimization, fix that boundary before
adding more language services.
