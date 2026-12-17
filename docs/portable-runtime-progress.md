# Portable runtime implementation

This log follows the [implementation plan](portable-runtime.md#implementation-plan).
Evidence below comes from local Linux builds under WSL. Hardware validation
and a run of the workflow on GitHub are separate checks. No physical
console results have been collected. The [service designs](portable-runtime-services.md)
use the measured array costs.

## Current scope

| Area | Local evidence | Open work |
|---|---|---|
| Baseline and target contract | Clean matched builds, typed SDK calls, trap reports and fault controls on 11 emulators | A new GitHub workflow run and the ARM64 host replay |
| Numeric programs | Original scalar exports, new closed calls, module state, startup and source diagnostics | Only programs with proven bindings, argument types and control flow qualify |
| Managed code | Bounded arrays, text, tables, records, closures, explicit exceptions and suspension | The adapters cover selected source forms. Arbitrary hosted operations can still require the interpreter |
| Language coverage | All 106 initial feature examples, plus additional probes and pinned original scripts | The reference inventory is mostly pending. No language meets the full AOT release gate |
| Hardware | Image preflight and measurement tools | Physical runs on DS, PowerPC, MIPS and 68000 for the earlier milestones, then all 11 for release |
| Optional bytecode and reload | Numeric modules, dispatch, compatible updates, pinned environments and parked frames on emulated DS and GameCube | Only trusted whole-module changes with unchanged layouts and signatures |

The [console test guide](../examples/console-gc/TESTING.md) explains how
to reproduce the fixtures. Measurements are specific to their linked
images. A passing feature example applies to that source and its tested
inputs. The dated results below retain the original inventory and
limitations at each step.

## Phase 0. Baseline

On 16 December 2026 two independent clean builds of the console archives,
CPU probes and feature images yielded identical allocated section totals,
CPU measurements and fixture inventories on each of the eleven targets.
The CLI and SDK installations were reused. The image digest identifies
the exact guest for each run. Packaging, random test identifiers and
emulator wall times are excluded from the size comparison.

Both runs passed all 37 required exports on each emulator. The other
69 fixture diagnostics were classified as unsupported. The additional
language and game batches also passed, as did a deliberately failing guest
on every emulator. This gives 1,812 positive guest checks across those
three suites in one pass, counting the repeated GC checks in every batch.
The JS host counter returned 6112 with and without LLVM. All 57 recorded
LLVM entries completed, across three installed functions.

| Target | Feature ELF text | Data | BSS | Scene stack touched | Scene peak requested |
|---|---:|---:|---:|---:|---:|
| DS | 49,952 | 1,940 | 24,968 | 708 | 9,552 |
| GBA | 82,224 | 6,452 | 20,324 | 708 | 9,552 |
| Mega Drive | 109,104 | 70 | 22,882 | 764 | 9,544 |
| PlayStation | 56,584 | 2,132 | 20,492 | 748 | 9,552 |
| GameCube | 139,998 | 30,100 | 214,688 | 816 | 34,128 |
| Wii | 267,082 | 52,632 | 552,992 | 816 | 34,128 |
| Wii U | 100,332 | 16,144 | 74,704 | 816 | 34,128 |
| 3DS | 89,868 | 7,000 | 81,680 | 700 | 34,128 |
| PSP | 170,596 | 3,944 | 95,908 | 748 | 34,128 |
| Vita | 153,984 | 2,588 | 355,464 | 692 | 34,128 |
| N64 | 154,604 | 3,000 | 14,316 | 868 | 9,552 |

All counts are bytes. Text includes allocated read-only data. The first
three columns include SDK startup and the test harness. The last two
come from a separate CPU model executing the C scene with allocator
instrumentation and a stack sentinel. They cannot be added to the ELF
numbers to infer hardware RAM requirements. Reproduce the comparison
using the [baseline instructions](../examples/console-gc/TESTING.md#build-measurements).

## Phase 1. Target contract

The [ABI test](../examples/console-gc/TESTING.md#freestanding-abi-and-trap-test)
passed on the Linux host and on every emulator. The guest record contains
the full trap code `0x4c00010f` on all eleven. On DS, the packed field
probe uses `ldr` and `ldm` for the loads. The object checks reject unexpected
undefined symbols or missing function sections. An LLVM unit test verifies
that an unannotated callback leaves its caller able to unwind at size
optimization. The 37 original exports, language batches, game and injected
failure control also passed.

The console opt-in supplies the ELF section policy and a four-byte lower
bound on record and kernel storage. Named imports can also return pointers.
The C ABI retains native pointer width. The runtime archive provides an
aborting trap hook and private math symbols. Clang and Lumen hand off
bitcode. The SDK-specific Rust specs are checked against the
[shared catalog](../examples/console-gc/targets.json).

The Vita feature ELF initially retained 53 unused math and trap symbols.
Enabling section removal and reserving one page for the SDK's import
metadata cut its text from 153,984 to 61,196 bytes. The GC-only control
now rejects links that keep an optional service. On DS the 37-export
feature ELF used 50,224 text bytes, 1,940 data bytes and 24,696 BSS bytes.
The separate ABI and math test used 59,460, 1,944 and 23,652 bytes
respectively. These are different workloads. Subtracting them does not
isolate the price of one service.

## Phase 2. Numeric programs

The original 37 and all 25 candidates passed four pairs of inputs on
every emulator. The additional 100 results matched hosted Lumen.
The 44 other examples still produced recognized standalone diagnostics.
The 62 are individual source examples, not a language conformance score.
The [numeric reference](../examples/console-gc/numeric_reference.py)
also checks refusal of reassigned, ambiguous and decorated bindings,
unknown or zero divisors, and undeclared or excessive recursion depth.
The DS feature batch with the first 60 exports used 55,872 text bytes,
1,940 data bytes and 19,048 BSS bytes. The last two exports ran in a
second image.

The [module test](../examples/console-gc/interop.py) passed on all eleven
emulators. It links two separately compiled JS modules. One uses a
nonunwinding typed C function during startup and in an exported function.
A second export reads the updated binding. The other module performs a
lexical read before initialization. Its first and second starts return
`0x4c000211`, with exactly one native side effect. Hosted Lumen also
returned two `ReferenceError` failures after one side effect. A hosted
Python import failed once, succeeded on retry and stayed cached. The
corresponding guest retry and cycle probes call the guard directly.

The [depth test](../examples/console-gc/source_trap.py) passed on all eleven
emulators. The eighth activation returned the expected result and a ninth
would have exceeded the declared depth. Each guest reported `0x4c000201`
and a block address resolving to `recursion.py` line 4 in its own ELF.
The M68k backend cannot select `llvm.returnaddress` in the pinned snapshot.
The test emitter uses an A6 frame only for modules containing that intrinsic.
The decoder checks the guest and ELF build IDs and interprets an address
relative to the exported function, including after relocation.

### One VM crate

The native ABI lives in `lumen-vm`. Compiler work can continue to call
`lumen_v1_initialize`, `lumen_v1_binding`, `lumen_trap`, `lumen_trap_at`
and `lumen_math_*` with the same signatures. The init, trap and math
exports use independent features `aot-init`, `aot-traps` and `aot-math`.
Only the last one pulls in `libm`. The console test archive selects all
three under its local `portable` flag.

Use `heap` or one of `gc-embedded` and `gc-minimal` for the shared
collector, heap and value representation. Each enables `alloc`. The
default hosted `runtime` still includes the heap and all host modules.
The [profile checks](../examples/console-gc/profiles.py) build each
numeric selection on its own and check dependencies, the final link and
behavior. The unhosted test ELF uses no C library or OS startup files.

On 17 December the six isolated Linux x86-64 links had no unresolved
references, Rust allocation functions, heap, interpreter, compiler or OS
dependencies. Each requested C entry was defined once. The same static
archives passed a C execution check. ELF sizes in bytes include the test
entry, so these numbers are only comparable within this table.

| Selection | Text | Data | BSS |
|---|---:|---:|---:|
| Core | 106 | 0 | 0 |
| Initialization | 583 | 32 | 0 |
| Traps | 194 | 0 | 16 |
| Math, retaining square root | 4,015 | 32 | 0 |
| Initialization and traps | 656 | 32 | 16 |
| All three | 4,542 | 40 | 16 |
| Core bytecode decoder | 825 | 0 | 0 |
| Binary64 interpreter, including decoder | 2,972 | 48 | 0 |
| Coroutine state transitions | 99 | 0 | 0 |

The last three links were added during phase 3. The first six matched
the earlier totals. Selecting `portable-bytecode` or `portable-interpreter`
does not enable the allocator. The decoder now uses just the length class
from the shared opcode declaration and checks the full word range before
reading any auxiliary words. This also keeps panic formatting and diagnostic
names out of the exercised path. Before this change the decoder fixture
retained 11,381 bytes of text and data combined and the interpreter fixture
retained 13,765. The coroutine test is a tiny state transition and LLVM
can inline it. These figures do not predict the size of an async program.

The hosted default library passed 145 tests. The heap, embedded and
minimal configurations each passed 46. The three numeric features
together passed both guard tests. With no features the library built
with no tests or dependencies.

### Limits of this increment

* [The compiler interface](../examples/console-gc/TESTING.md#standalone-programs)
  accepts several inputs and emits one object or portable module with a
  link report. The initial measurements used double arguments and a double
  result. The lower-level C ABI supports pointers.
* Dynamic numeric state is implemented for a closed JS/TS module with
  plain declarations, numeric literals, reads of earlier bindings and
  declared native calls with literal arguments. Side-effectful initializers
  run in source order. The initial measurements used single-file modules.
  General language-specific lazy imports remain open.
* The generated call-depth bound counts frames, not target stack bytes.
  Calls into the host and compiler builtins require additional space.
  JavaScript has function and call-site lines. CIL identifies the assembly
  and IL offset until source sequence points are available. The forced
  trap test does not install platform CPU fault handlers.

## Phase 3 and the managed array experiment

The new [interop fixture](../examples/console-gc/interop.py) links closed JS
module graphs and guarded CIL exports. It sends borrowed UTF-8 bytes through
an explicit typed import. A control deliberately changes the final SDK
result. It must fail exactly the named guest assertion. This change also
adds an opt-in portable bytecode decoder, a small arithmetic interpreter
and the coroutine contracts under separate Cargo features on the VM.

The [array experiment](../examples/console-gc/TESTING.md#managed-array-experiment)
uses the VM heap directly. Compiler-side lowering and target-side services
can be selected independently. The probes keep the storage and ownership
ABI private and compare the CIL method to a matched scalar link.

The merged archive passed the 62 required numeric probes on each of the
eleven emulators, including the original 37. The scalar inventory still
reports 44 unsupported cases. The ABI and source-trap fixtures passed on
all eleven. Those three suites recorded 910 successful guest checks with
the repeated GC checks included. The SDK fixture recorded another 200,
including the JS graph and the CIL constructors. The managed tests below
added 60 for a total of 1,170. All eleven emulators detected both injected
faults. The SDK run reported only `sdk/borrowed-bytes` with code 254, and
the GC control reported only `gc/native-lifetimes` with code 254. No
physical device results are available for the DS, PowerPC, MIPS or 68000
smoke tests. The local reports are under `target/portable-baseline/phase34`.

The hosted comparison exposed a failure in a cyclic JS import. A dependency
could throw before its cycle left the evaluation stack. The importer ran
anyway and the dependency's internal promise produced an extra unhandled
rejection. The shared evaluation path now propagates the original error,
and tracks public promises separately. The focused set passed 27 tests,
including failed cycles, async dependencies, repeated imports, caught and
uncaught failures. The CLI selected only the requested frontends, typed
support and `llvm-managed`. Its resolved tree excluded Node, Web and HTML.
The runner passed 41 host tests. The console workflow passed actionlint.

### Phase 4 measurements

The array path passed all 24 managed checks plus six repeated GC checks
on each of DS and GameCube. Both guests ran with optimization disabled
and with size optimization. The hosted CIL entry gave the same four sums.
The compiler refused a non-double array and an observer without a managed
entry. These results cover a fixed array local to a single method. They do
not promote arbitrary arrays to the scalar ABI.

These matched CPU links contain the small C driver, the exported CIL
method and only the retained archive members. Text includes read-only
data. Data and BSS were zero for all eight links. All sizes are bytes.

| CPU | LLVM | Scalar text | Managed text | Increase | Peak requested | Stack touched, scalar / managed | Median host time in µs, scalar / managed |
|---|---|---:|---:|---:|---:|---:|---:|
| DS | None | 1,224 | 13,844 | 12,620 | 8,580 | 52 / 476 | 416 / 3,262 |
| DS | Size | 1,208 | 13,852 | 12,644 | 8,580 | 52 / 476 | 406 / 3,249 |
| GameCube | None | 136 | 15,152 | 15,016 | 33,156 | 16 / 496 | 118 / 3,074 |
| GameCube | Size | 92 | 15,116 | 15,024 | 33,156 | 16 / 496 | 113 / 3,018 |

Times are medians of five host wall-clock samples under Unicorn and include
context setup and teardown. No physical console timings were inferred.
The scalar driver allocated nothing. The managed driver used one 8,192
or 32,768 byte slab plus 388 bytes of control storage. Refusing requests
1 through 6 independently returned a resource error with no leaked
allocation. Both optimizations made the same calls, including one create,
one borrowed slot read, three writes, four reads, one release and one
explicit poll. The observer and unused runtime services did not survive
the small measured link.

In isolated VM tests, the managed minimal profile with counters passed
52 tests, the embedded profile without counters passed 51, and the portable
interpreter and coroutine selection passed nine. The compiler tests
included 18 focused LLVM tests and the typed console catalog test.

## Phase 5. Shared storage

The [service design](portable-runtime-services.md) lists the feature gates,
representation choices and bounds. These results use the same source
revision and exactly the same generated CIL array objects for both
archives. Text includes read-only data. Each row uses size optimization.
The all-storage profile enables records, strings and tables as well as arrays.
The differences include the payload handling that can survive section
collection even when no field, string or table API is called.

| CPU | Scalar text | Array-only text | All storage text | Extra text for storage | Peak requested, both | Array-only / all storage stack touched |
|---|---:|---:|---:|---:|---:|---:|
| DS | 1,208 | 14,112 | 15,324 | 1,212 | 8,580 | 476 / 468 |
| GameCube | 92 | 15,512 | 17,232 | 1,720 | 33,156 | 496 / 464 |

Both archive selections passed the six individual refusal points, with
and without LLVM size optimization. The helper sequence and allocation
counts matched. Each scalar control allocated nothing. The all-storage
archive is useful for the matrix. The smaller selection should be used
when a program requires arrays alone.

The portable common crate passed nine tests, the managed VM with all
storage services passed 75 and the embedded array profile passed 53.
The host fixture runner passed 47 tests. Nine allocator-free profiles
and nine service dependency graphs passed the isolation checks. These
are separate from the language comparisons and console runs.

On 17 December 2026 the local emulator matrix passed 752 numeric checks
and 310 storage checks on all eleven targets combined. Another 60 array
controls passed on DS and GameCube. These totals count repeated GC
checks at boot. There were no failed cases, errors or skipped groups.
Of the 106 feature probes, 62 used the scalar path and 18 used managed
storage. The remaining 26 had no passing AOT path in this run. The
managed group includes arrays in eight languages, allocations in six and
string lengths in four. All 18 matched their hosted vectors. The
compiler refused eight invalid storage cases and twelve earlier invalid
numeric programs. The local reports are under
`target/portable-baseline/phase5`, including `matrix.md`, the section
measurements and the first failures before the target fixes.

The PlayStation fixture exposed a delayed MIPS I load at a call to
`__nedf2`. The Mega Drive rejected a 68020 multiply emitted for Rust's
allocation size check. After that fix, a sign-extended positive word in
the Mega Drive driver broke the UTF-16 comparison. The [target
notes](../examples/console-gc/README.md#experimental-cpus) document the
three remedies in the console fixture toolchains. The two affected
emulators passed with the original expected values. Physical-device
confirmation, hosted GitHub jobs and ARM64 replay remain outstanding.

## Phase 6. Calls, captures and exceptions

On 17 December 2026 the local emulators passed the six closure probes
(JS, TS, Lua, Luau, Python and GDScript) and the two numeric exception
probes (JS and TS). These use the original sources and the same four
vectors as hosted execution. The [call fixture](../examples/console-gc/calls.py)
also checks nested handlers, a rethrow, an exception crossing two calls,
cleanup with competing outcomes, a captured parameter that outlives its
factory and dispatch on a preallocated receiver. The last test uses a
native method table. General virtual calls remain a separate language
capability. See [the ABI and limits](portable-runtime-services.md#calling-convention-and-proof-limits).

| Measured quantity | DS | GameCube |
|---|---:|---:|
| Direct add, scalar-only and combined, bytes | 12 | 8 |
| Compiled JS closure entry, bytes | 548 | 592 |
| Call image text and read-only sections, bytes | 69,836 | 157,294 |
| Call image writable data / BSS, bytes | 1,940 / 21,472 | 33,028 / 194,464 |
| Size-optimized array control overhead with all selected services, bytes | 14,468 | 17,508 |

The direct add matched the scalar object's pre-link code byte for byte
and kept the same software floating-point relocations. The full images
include SDK startup, the reports, all controls and the GC fixtures.
The array control is a separate matched link. Its overhead increased by
352 bytes on DS and 368 bytes on GameCube compared with Phase 5.

The combined VM configuration passed 81 tests. The call, exception,
string and record profiles passed 55, 51, 53 and 52 tests respectively.
There were 19 LLVM tests and 54 host fixture tests. Seven invalid call
graphs or bindings were rejected. The emulator rerun passed 752 numeric,
310 storage and 244 call checks plus 60 DS and GameCube array controls,
including the repeated GC checks. Across the original 106 probes, 62
used a direct export, 18 used shared storage and 8 used the new services.
The other 18 remain unsupported by these paths.

A Wii U compiler option was lost at object emission. The corrected
fixture selects `-crbits` for both objects and rejects CR NAND in their
executable sections. On N64 the high-bit capture descriptor exposed
the N32 calling convention for 32-bit words. Emitting sign extension
for arguments and results corrected all nine failures with the original
descriptor. Both affected platforms passed the reruns. Local measurements,
the matrix and the initial failure reports are under
`target/portable-baseline/phase6`. Hardware, ARM64 replay and hosted
GitHub jobs were outside this local run.

## Phase 7. Host-driven suspension

On 17 December 2026 the [suspension fixture](../examples/console-gc/suspension.py)
matched 18 hosted traces. JavaScript and TypeScript each cover a generator,
an immediate promise, one and two await points, a pending completion and
a rejection. Python covers a generator and a lazy coroutine. Lua and Luau
yield inside a caller. GDScript waits on a signal. A C# method compiled by
the .NET SDK awaits a pending `Task<double>` and adds a constant. The
compiler checks the generated state machine, including the dispatch slot
and catch range. An extra observable call causes rejection.

The first version used two allocation classes. With a one-slab arena,
28 of 29 suspension cases failed on every guest. Reserving the activation
record in the frame class keeps ordinary records compact and makes both
fit in the original slab. A test fits two frames, one short record and a
full record with a counted reference in one chunk and collects between
owner transfers. Another deliberately uses a normal small record and
verifies the frame allocation refuses without publishing a handle.

The unused-service check caught a separate size regression. Directly
calling frame cleanup from ordinary release pulled in the resume driver.
Installing cleanup on first frame creation reduced the DS array control
from 20,648 to 16,436 linked text and read-only bytes, 760 bytes above
the Phase 6 combined archive. Neither the driver nor the extra catch
helper remains in this link. This is the cost of the combined archive
on one array probe. It does not measure a complete application.

The runtime tests passed with the integrated services (94), frames only
(67) and embedded jobs (68). The 58 runner tests, isolated feature checks,
workflow lint and ten negative suspension compilations passed. Across
11 local emulators the corrected images passed 354 suspension checks,
including the repeated GC controls. The other images passed 752 numeric,
310 storage and 244 call checks plus 60 DS and GameCube array controls.
The audit matched each report to its specific linked image. A direct add
was still 12 bytes on DS and 8 on GameCube.

The [C fixture](../examples/console-gc/managed/suspension.c) drives the
generated functions and supplies the parent of the nested yields. Early
close and delegation here are ABI checks. They do not prove arbitrary
suspended source handlers or indirect Lua calls. The new probes are a
separate inventory from the original 106. Local measurements, failure
reports and the feature matrix are under `target/portable-baseline/phase7`.
The GitHub workflow, ARM64 replay and physical hardware remain unverified
in this local run.

### Nested source calls and unconditional cleanup

A second 17 December run added direct nested suspension in JavaScript,
TypeScript, Python, Lua and Luau. Each generated chain preserves both
callers' inputs and yields from the innermost of three frames. The tests
also exercise each partial construction failure, throw, close and last
owner drop. A separate set checks a single protected yield in JS, TS
and Python. Returning from `finally` replaces normal and abrupt
completions. JS and TS also cover a replacement throw. A general suspended
handler or a combination of delegation and cleanup still needs more work.

The host matched 28 source traces and rejected 17 unsupported programs.
Separate CLI checks passed for `llvm-suspension` and `llvm-delegation`
with `llvm-control` disabled. The VM runs passed 94 combined, 66 frame,
67 delegation and 67 job tests. The 58 runner tests, workflow syntax,
freestanding profiles, 52 hosted feature references and 12 numeric
refusals also passed.

All 11 emulators passed 464 suspension checks and 244 call checks.
DS and GameCube passed 60 managed array checks. These totals include
each boot's GC controls. No case was missing, failed or skipped.
In the size-optimized array control with the combined service archive,
the DS text delta was 15,228 bytes, peak request 8,648 bytes and touched
stack 540 bytes. The GameCube figures were 18,636, 33,224 and 544 bytes.
These are control image costs, not the size of an isolated generator.
See `target/portable-baseline/phase7x/matrix.md` for the individual guest
results. This run used local emulators only.

## Phase 8. Language plans, closed generics and strings

On 17 December 2026 the inventory audit matched all ten pinned lists.
This included local vector discovery from the unfiltered .NET TSV,
the pinned JIT projects, the CPython modules and the Test262 tree.
The workflow, 66 host runner tests and the plan checker without
site packages passed. The host matched 65 scalar and storage/call
oracles and 28 suspension traces. It rejected 12 numeric programs
and 14 storage or binding errors. These included an open generic,
a reference-only marker, an unpaired C# surrogate and a user-defined
method named `get_Length`.

The local matrix passed all 1,419 assignments (129 examples on 11
emulators). That includes 92 of the original 106 examples, eight
Unicode cases, a closed generic owner with two distinct method
instantiations and 28 suspension traces. Fourteen original cases
remained pending at this checkpoint.

| Guest group | Passed |
|---|---:|
| Language fixtures and numeric Test262 | 1,324 |
| Scalar examples | 763 |
| Storage | 442 |
| Managed calls | 244 |
| Suspension | 464 |
| Array experiment, DS and GameCube only | 60 |

The 3,297 guest checks include repeated GC controls. There were no
failed required cases or emulator errors. The numeric adapter ran
6,814 assertions per console, covering 88 of 53,575 pinned files.
The remaining 53,487 files account for the runner's four skip groups
per target. None received a full-script pass or an exclusion.
The stricter release check failed as expected while the reference
inventories were pending.

All 129 entry sizes were present on every target. The two-instantiation
CIL example occupied 12 bytes on DS and 8 on GameCube. The Unicode
entry bodies ranged from 440 to 600 bytes on DS and from 564 to 772
on GameCube. Shared services and literal data are charged separately.
The direct addition control remained identical. See
`target/portable-baseline/phase8/{matrix.md,coverage.json,bodies.json,sizes.json}`.
These observations come from local WSL tools, CPU models and emulators.

## Phase 8. Closed classes, delegates and discarded errors

On 17 December 2026 all 149 feature examples passed on every local
emulator, giving 1,639 feature results. All 106 original examples are
included. Each console ran 63 numeric exports, 32 storage probes,
26 call and exception probes and 28 suspension traces. Six of these
examples use subtraction to check argument order. The CIL receiver
has different public and explicit interface implementations.

The complete rerun passed 3,517 guest checks including the repeated
GC controls. These comprised 1,324 language and projected Test262
cases, 763 scalar cases, 464 storage cases, 442 call cases, 464
suspension cases and 60 array controls on DS and GameCube. Each
of the five new handlers kept signed zero, passed NaN through and
reported an allocation refusal outside its catch. The four projected
skip categories per console and the reference-suite release gate
remained open.

The host matched 85 value oracles and 28 suspension traces. All 69
runner tests, both isolated managed compiler profiles, the pinned
inventory checks and workflow lint passed. The compiler rejected 12
numeric, 16 storage and 22 call witnesses. The rejection checks cover
a second captured field, a reordered interface bridge, a constructor
with effects, a changed method key and mismatched exception types.

| Entry body in bytes | DS | GameCube |
|---|---:|---:|
| JS single-field allocation and update | 428 | 544 |
| CIL single-capture delegate | 548 | 592 |
| Stateless dispatch in JS, TS, Python and CIL | 296 | 384 |
| Lua and Luau method with a capture | 548 | 592 |
| Empty exception object in Python and CIL | 396 | 448 |
| Literal-message handler in Pascal | 400 | 464 |

The separate scalar control still matched the CIL addition byte for
byte on both consoles. The entry sizes exclude shared routines.
The guest reports, LLVM listings, linked sizes, refusals and complete
matrix are under `target/portable-baseline/phase8d/`. These runs
provide emulator evidence only.

## Phase 8. First original upstream scripts

The 17 December 2026 run passed all 228 native assignments of 30
Test262 numeric-literal files in JavaScript and TypeScript. DS and
GameCube ran the full selection. Each other console ran six from the
same selection. Each script had to pass both default and strict mode.
That produced 2,504 calls to the numeric assertion harness. All 308
guest checks passed, including repeated GC and harness controls.
The host ran the same files against Test262's assertion implementation.
The negative controls verified NaN, signed-zero disagreement and the
position of a deliberate mismatch. Seven invalid scripts were refused.

The compiler accepted the isolated script profile and the combined
language profile. The JS profile without script support still checked.
Workflow lint, the 74 runner tests and the plan checks passed. The
first artifact audit expected a batch index even for a single image.
After sharing the replay reader, 23 coverage and replay tests and
the complete artifact audit passed. The summary reused the previous
149-example run. All of these checks ran locally.

The script and control entry bodies ranged from 36 to 540 bytes on
DS and from 52 to 444 bytes on GameCube. The recorded artifact set
is `target/portable-baseline/phase8e/`. Each language had 114 original
script passes and no reviewed exclusions. The release gate still refused
the remaining reference inventories. Passing the 88 numeric projections
does not clear any original test.

## Phase 8. Integer output and indirect CIL calls

The 17 December 2026 run added two original programs on all eleven
emulators. One C# file takes the addresses of two static methods with
different arities and invokes them with `calli`. One GDScript file
prints the counter in a while loop. The compiler resolved both CIL
pointers and unrolled the five-iteration loop. The emitted code calls
the test host with exact signed values. The test compares every byte
of the decimal lines, including a separate pair of signed endpoints
for each width. .NET and hosted Lumen agreed for C#. The checked-in
Godot result and hosted Lumen agreed for GDScript.

| Console | C# body (B) | GDScript body (B) |
|---|---:|---:|
| DS | 24 | 68 |
| GameCube | 44 | 88 |
| Mega Drive | 38 | 90 |

These are linked function sizes. The formatter and driver are separate.
The first Mega Drive run caught three incorrect outputs. The optimized
IR retained its variable digit offsets but the LLVM 24 68000 selector
lost the index on a stack-relative operand. The emitter now places
affected frame bases in an address register. The resulting arena
control grew by 102 bytes and kept the same peak requests and stack
usage. All 27 original-suite checks and 127 additional storage, call
and suspension checks then passed on that emulator.

The combined run passed 387/387 guest checks, including controls and
250 original program assignments with 2,581 assertions or lines. The
original-script count covers JS, TS, C# and GDScript only. The summary
reused the earlier 149 examples and 88 projections. Workflow lint,
the 76 runner tests, 14 focused coverage tests, 24 final protocol
tests, four binding tests, two integer-formatting tests, three isolated
compiler profiles and the combined compiler passed. All 16 invalid
programs were rejected. The release gate still refused pending suites.
Local artifacts are in `target/portable-baseline/phase8f/`.

## Phase 9. Hardware measurements and evidence

The physical gates are **open**. No supported device or debug bridge was
attached for these runs. Use the [capture instructions](../examples/console-gc/TESTING.md#physical-test-captures)
to run the exact preflighted images and combine observations with the
matching emulator jobs. An upload or a successful emulator run alone
cannot satisfy a physical gate.

The optional `device-metrics` test feature records outstanding and peak
bytes requested by Rust, measured inside the existing slab and bookkeeping
reservation. The CPU harness compares both counters with the independent
allocator hooks, including forced failures. The 68000 backend could not
select the PC-relative store to the second word of an array. Two separate
four-byte symbols avoid that addressing mode. The device fixture uses a
dedicated, painted 8 KiB stack with a 256-byte guard and an ABI-specific
call trampoline. On GBA the initial internal RAM link overflowed. The
corrected map places this stack in external RAM at `0x02000000` and the
arena in internal RAM at `0x03002000`.

Only the interop test measures the lifetime, arena, GC and typed SDK
stages. Per-frame, polling and finishing-step maxima come from the same
benchmark loops. The four-line display binds readings to the guest ID
and adds a transcription check. The report retains raw ticks, the clock
frequency, device details and hashes of capture files. Rates and hardware
identity need operator verification. SDK allocation peaks and the SDK
caller stack are outside this fixture. A zero-tick interval cannot prove a
zero-cost collector pause.

The local integration run booted 149 positive images. DS and GameCube
used 16 each, the other nine used 13 each. The 4,308 passing checks
include repeated GC setup cases. The 44 skipped groups still describe
the limits of numeric Test262 extraction. The independent language
inventory recorded 1,639 feature assignments and 250 original program
assignments passing. All 22 deliberate GC and SDK faults were detected.
The host runner passed 83 tests, and actionlint accepted the workflow.
Both the physical-only and full release checks refused this run.

The local `target/portable-baseline/phase9/` output contains
`matrix.md`, `coverage.json`, `hardware.json`, per-target evidence
and `device-PLATFORM/` directories with verified images, plans, compiler
identifiers, ELF files, maps and **blank** capture templates. Its build ID
is `local-p9`. This was a serialized Linux run under WSL. No physical
results, GitHub workflow execution or separate ARM host replay are
claimed by these counts.

## Phase 10. Packed bytecode

The optional bounded numeric package booted alongside AOT on emulated
DS and GameCube without a JIT or parser. The same native caller and SDK
shell also ran a direct control. Its linked image omitted the loader and
interpreter. On each machine all seven packet checks and six repeated
setup checks passed. Both deliberate failure controls were detected.
The Linux host ran 2 core, 3 writer, 14 hosted container, 4 standalone
interpreter, 8 package and 15 hosted bytecode tests in isolated selections,
plus 85 runner tests, actionlint and the profile audit. The bare
interpreter still links without an allocator. The optional module loader
uses fallible allocation.

| Emulator | Package | Direct text | Mixed text | Δ text | Δ data | Δ BSS |
|---|---:|---:|---:|---:|---:|---:|
| DS | 308 | 40,176 | 54,512 | +14,336 | 0 | +2,048 |
| GameCube | 308 | 129,374 | 139,774 | +10,400 | +320 | −10,720 |

These linked byte counts include test code. The main alignment fill in
the maps changed from 0x20e to 0xa08 on DS and from 0x7b30 to 0x5130
on GameCube. The smaller GameCube BSS does not indicate a smaller
working set. Local reports, maps and guest images are in
`target/portable-baseline/phase10/`. This package uses numeric,
single-frame bodies only. No physical or ARM-host run is recorded.

## Phase 11. Optional replacement

The [numeric slot](portable-runtime-services.md#phase-11-replacing-a-numeric-module)
passed 129 consecutive host publications. The tests covered a full
retirement table, independent pins released out of order, zero allowed
pins, an invalid unused body, layout and dependency changes, stale
versions, busy guards and exact overlap limits. The host ran the
interpreter (4 tests), package (8), generator (14), reload (15), combined
(22) and hosted bytecode (24) selections separately. The runner's 85
tests, isolated dependency and link audits and actionlint passed.

On both emulators each reload session used eight compatible versions and
one deliberately incompatible frame. Each of four sessions kept an old
closure and a suspended generator across a successful swap. The owner
applied the returned state after each later swap and obtained 128.
The test checked the slot ledger against allocator requests, including
the staged and retired versions. All allocations had been released at
the end of each session. The test arena reuses its space only when the
last live allocation is freed.

| Emulator | Direct text | Packed text | Reload text | Reload Δ text | Reload Δ data | Reload Δ BSS |
|---|---:|---:|---:|---:|---:|---:|
| DS | 40,700 | 56,084 | 69,584 | +13,500 | 0 | +2,880 |
| GameCube | 129,822 | 141,470 | 151,550 | +10,080 | +3,008 | −13,088 |

The deltas compare reload to packed within this run. They include
3,276 bytes of embedded versions, fixture logic and alignment. The
combined archive enables both generators and allocation counters, so
the controls differ from Phase 10. On each emulator all 24 checks
passed, including 8 replacement cases, 7 packet cases and 9 setup
checks. Each injected failure was detected separately. The images,
link maps, logs and measurements are in
`target/portable-baseline/phase11/`. This establishes the numeric
whole-module protocol in emulation. The host still owns reload timing,
state updates and side effects.

## Phase 8 continued. Math and script arguments

On 17 December 2026 the hosted references matched 102 scalar, storage
and call examples, including 18 new math programs. The compiler
rejected all 17 invalid numeric inputs and 24 invalid original-program
controls. Five isolated common math and conversion tests, seven
compiler feature selections, ten allocator-free links, the dependency
checks, actionlint and 86 runner tests passed. The Python SSL binding
still emitted a naming warning.

LLVM 22 aborted when lowering IEEE minimum or maximum on GameCube,
Wii U, 3DS and Vita. Substituting external calls in the same bitcode
isolated the failure. Closed reductions now call the VM primitive that
hosted JS uses. The linked math profile retained 8,191 bytes of text,
64 bytes of data and no BSS in the host allocator-free fixture.

| Emulator | Heading | Round and root | JS rounding | JS extrema | JS word operations | JS elementary |
|---|---:|---:|---:|---:|---:|---:|
| DS | 40 | 144 | 196 | 132 | 60 | 128 |
| GameCube | 52 | 116 | 140 | 100 | 68 | 104 |
| Mega Drive | 64 | 188 | 272 | 180 | 92 | 152 |

These are function body bytes. The table excludes shared math helpers
and test code. The local run rebuilt all eleven archives, booted both
scalar batches and ran original programs on every emulator. All 1,976
checks passed including harness and GC controls. The 81 scalar examples
contributed 891 assignments. Each JS and TS frontend ran 124 pinned
Test262 scripts on DS and GameCube and 18 on each remaining console.
Together with the CIL and GDScript programs, that gave 842 original
assignments and 8,121 assertions or output lines in the guest.

The combined report reuses Phase 9 storage, calls, suspension and numeric
projection results. It shows 1,837 of 1,837 feature assignments and zero
reviewed exclusions. All language release gates remain open. See
`target/portable-baseline/phase8g/` for the matrix, linked symbol
sizes, inputs, verdicts and refusal diagnostics. No hardware run or
GitHub job was part of this measurement.

## Phase 8 continued. Independent language preparation

On 17 December 2026 all eight language jobs were exercised locally.
They prepared 81 scalar exports and verified 103 hosted comparison
records (including CIL startup) and 17 numeric refusals. The four
jobs with required original programs prepared those too. Each script
frontend now runs its own harness and rejection controls. The 90
runner tests, plan audit and actionlint passed.

The eleven emulator jobs used these artifacts and the previous batch's
unchanged target archives. They linked and booted the scalar and original
program images again. The 2,079 passing checks include the extra GC
and harness checks from separating languages. The program counts are
unchanged. Removing Python's scalar artifact and TypeScript's original
artifacts in a separate GBA run failed both commands and preserved all
73 remaining scalar and 20 remaining original guest passes. Neither
absence was reclassified as an exclusion. The coverage release command
also failed as expected.

The [workflow](../.github/workflows/consoles.yml) has separate
fail-fast-disabled matrices for language inputs and platform boots.
It shares the host tools once. An original program backend abort is
isolated per module. A missing SDK, link failure or broken emulator can
still affect the whole target. See `target/portable-baseline/phase8h/`
for the local matrix and partial failure logs. GitHub-hosted and physical
runs remain separate.

## Phase 8 continued. Numeric collections and ordered reductions

On 17 December 2026 the storage suite passed 607 guest checks across
11 emulators with zero failures, errors or skips. Each image executed
43 language exports and nine direct controls in addition to the GC
checks. JavaScript and TypeScript now exercise numeric Map replacement,
membership and Set deduplication. CIL exercises the closed double
Dictionary, List growth, aliasing and indexers, plus LINQ Sum and
Average. The controls include distinct NaN payloads, signed zero, a
full table, an untouched output on a miss, an invalid vector prefix
and a sum whose value depends on evaluation order.

The 92 runner tests, actionlint, four isolated CLI builds, six hosted
JS collection tests and the isolated profile audit passed. VM tests
passed for table alone (66), numeric keys with minimal GC (67), prefix
sums with minimal GC (54) and combined storage with observation (77).
There were 114 matching hosted references, 17 scalar refusals and
29 storage refusals. The CLI build retained the Python SSL callback
naming warning.

| Target | Numeric map/set export bytes | CIL list export bytes | Five map helpers | Prefix sum helper |
|---|---:|---:|---:|---:|
| DS | 416–600 | 456–600 | 4,216 | 240 |
| GameCube | 400–624 | 512–600 | 4,148 | 244 |
| Mega Drive | 412–608 | 472–634 | 5,044 | 290 |

These are symbol sizes from the linked image. Shared callees, the test
driver and other sections are outside these totals. The local matrix
in `target/portable-baseline/phase8i/` combines this storage run with
the preceding unchanged guest results and 81 freshly compiled scalar
exports. It reports 1,958 passing feature assignments (178 per console).
The reference and hardware release requirements are still open.

## Phase 8 continued. Shared managed inputs across emulator jobs

On 17 December 2026 the eight language preparations produced 43 storage,
26 call and 28 suspension exports. The compiler rejected the 29 storage,
22 call and 17 suspension negative cases with the expected diagnostics.
The 98 runner tests, workflow lint and plan audit passed. Each of the
11 emulator jobs consumed the same source, bitcode, ABI and oracle
records, emitted the target objects and ran the SDK images. All
1,513 checks passed, split across storage (607), calls (442) and
suspension (464), with zero failures, errors or skips. GBA's local
one-step call command produced a byte-identical driver and driver object.

Three additional GBA runs withheld one artifact each. The commands
failed, reported the missing assignments, ran the other languages
and refused to qualify the partial sets for hardware.

| Suite | Withheld language | Missing exports | Remaining exports passed |
|---|---|---:|---:|
| Storage | CIL | 9 | 34 |
| Calls | JavaScript | 4 | 22 |
| Suspension | Python | 4 | 24 |

The local WSL report under `target/portable-baseline/phase8j/` combines
these new guest results with earlier unchanged scalar, projection and
original-script results. It retains all 1,958 feature assignments.
No hosted Actions, ARM replay or physical-device result is inferred
from these runs. The full reference gate correctly remained open.

## Phase 8 continued. Python exits, cleanup and Pascal integer expressions

On 17 December 2026 the full console compiler and the isolated Python
stream, Pascal integer and Pascal stream configurations built. The 104
runner tests, workflow lint and plan audit passed. The 85 scalar exports
included four additional Pascal probes for logical shift, signed division,
wrapping and the minimum integer divided by minus one. The hosted checks
covered 118 references and 19 scalar refusals. The original-program
compiler rejected all 58 negative examples across six frontends.

The guest compared five unmodified Python programs against CPython and
hosted Lumen. They exercise output before an exception, cleanup order,
index and conversion errors, an exit message and a numeric exit status.
The oracle compares the final diagnostic without the host traceback.
Pascal's original operator program matched all 23 lines. Separate
controls cover embedded NUL, non-ASCII text, replacement of a pending
failure during cleanup and signed 64-bit endpoints.

| Console | Python body range in bytes | Pascal operators in bytes |
|---|---:|---:|
| DS | 56–148 | 1,236 |
| GameCube | 84–192 | 1,280 |
| Mega Drive | 72–196 | 1,788 |

All 11 emulators passed 2,281 checks in these two suites with no errors,
failures or skips. This includes controls and repeated GC tests. The
908 original program assignments contained 8,594 observations. The local
WSL report in `target/portable-baseline/phase8k/` reuses unchanged
managed and projection results and records 2,002 small feature passes
(182 per console). Unassigned upstream programs still prevent release.
These are local emulator results only.
