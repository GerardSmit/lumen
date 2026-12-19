# Standalone AOT and emulator coverage handoff

**Paused on 17 December 2026 in the shared Lumen checkout.** Implementation and validation stopped at the handoff request. No worker or validation command remains active in this workstream. Preserve the uncommitted changes. Resume only on Gerard's explicit instruction.

**All eight language labels have generated native code that passed on all 11 local emulators. No language has demonstrated general-purpose standalone AOT.** The most important blocker is the shared managed compiler's treatment of lifetime and control flow. It rejects every managed backedge. A scalar loop and a separate array example can both pass while a loop over that array fails to compile. Several adapters also recognize the exact source or instruction layout of a small example.

The [revised plan](portable-runtime.md#general-purpose-standalone-aot) takes precedence over the earlier phase sequence. Use [the workspace rules](../AGENTS.md). Lumen owns the compiler, VM services, ABI and host-controlled entry points. Console shells, SDK calls, memory instrumentation, result reporting and image packing here are test fixtures. Ember owns platform and game services, scheduling, integration and shipping. No Ember file was edited.

## Which results to trust

The checked-out branch was `main` at `a41a296345de060fbc013d8816dcf623465739b9`. This identifies the base only. The runs used uncommitted copies in WSL, from a checkout shared with other work. There is no single tested commit for the results below. No new validation was run to prepare this handoff.

Local evidence lives under [target/portable-baseline](../target/portable-baseline/) on this machine. These ignored artifacts do not accompany a source checkout. Paths such as `phase8k/` below are relative to that directory. The [implementation log](portable-runtime-progress.md) preserves the chronology and [service notes](portable-runtime-services.md) describe the ABIs and earlier measurements.

| Evidence | What actually ran | What changed or was reused |
|---|---|---|
| [phase8k](../target/portable-baseline/phase8k/matrix.md), `local-p18` | Latest scalar and original-program runs. All 11 platforms passed 1,005 scalar-suite checks and 1,276 original-suite checks. No failed cases, errors or skipped groups in these two suites. | Added Python and Pascal stream lowering, Pascal word arithmetic and four probes. Linked against the earlier P16 target archives. Copied managed and language/projection summaries from the preceding results. |
| [phase8j](../target/portable-baseline/phase8j/matrix.md), P16 | Latest managed rerun on all 11 after splitting preparation by language. Storage 607, calls 442, suspension 464. All 1,513 passed with zero failures, errors or skipped groups. | Predates the P17–18 CLI, scalar, stream and frontend edits. Managed guests were not rerun with the P18 compiler. |
| [phase8i](../target/portable-baseline/phase8i/matrix.md), P14–15 | Storage, numeric keys, list/reduction and dependency isolation. `sizes.json` records linked symbol sizes. | Predates the preparation split. P16 subsequently reran the managed cases. |
| [phase8h](../target/portable-baseline/phase8h/matrix.md) and [phase8g](../target/portable-baseline/phase8g/matrix.md) | Independent scalar and original input preparation, then partial-artifact controls. Earlier math expansion and 124 original Test262 scripts per JS/TS frontend on DS and GC. | Predate the collection and stream work. Their then-current counts are superseded. |
| [phase9](../target/portable-baseline/phase9/matrix.md), `local-p9` | Last broad device-instrumented integration. 149 positive images, 4,308 positive checks, 44 projected skip groups, 22 injected failures detected. | Earlier than the later Phase 8 expansions. Only 149 feature examples per console and 250 original program assignments then. The image packs and old SDK, ABI, scene, source trap, projection and device measurements belong to this older build. |
| [phase10](../target/portable-baseline/phase10/matrix.md) and [phase11](../target/portable-baseline/phase11/matrix.md) | Separate DS and GC experiments with a native caller, an optional numeric bytecode package and replacement. | Different execution modes. Exclude these from native language coverage. No extension planned during the AOT priority. |

The P18 source-copy script was created around 08:32 UTC. Later working-tree edits include the CLI manifests and VM `init.rs`, `bytecode/lang.rs`, `bytecode/run.rs`, `bytecode/jit/helpers.rs` and `bytecode/jit/translate.rs`. These files are shared with concurrent work. The P18 logs do not verify their current contents. The ownership and priority text in `AGENTS.md` and the plan changed after that snapshot too. Treat every pass as evidence for the recorded build only.

### Work stopped before integration

An **unapplied, uncompiled draft** is preserved under `target/portable-p19-preview/{before,after}/`. It contains nine file paths across the VM, CLI and Luau manifests, VM LLVM stream exports and predicates, CLI program parsing, and Luau `lang.rs` and `lang/checks.rs`. There was no live `llvm-checks` feature in the validated compiler. No guest, hosted comparison, CI job or suite assignment was completed for this draft.

The draft tried to specialize closed Luau ASTs into assertion events and a UTF-8 module return. It carries locals, captures, varargs, result packs and fresh table methods in the compiler. This bypasses general runtime value flow, accepts only a very narrow set of statements and would let constant outcomes dominate the test. **Do not apply the overlay wholesale.** The manifest copies also predate concurrent changes. Keep the unmodified `explicit_type_instantiations.luau` as a candidate for real call, multi-result, vararg and receiver semantics. The new priority arrived before the proposed cross-language capability report or general managed-flow work began.

## What passed in the guest

A **feature assignment** is one small source example on one target. A **reference assignment** is an original file under one language label on one assigned target. A **guest check** can instead be a control, GC setup repeated for each image, or one of several modes. These counts overlap and must not be added as independent programs. The native path compiled source to LLVM bitcode, emitted a target object, linked an SDK test executable and read the guest verdict. Hosted comparisons and CPU-only runs are separate evidence.

### Per-language coverage

Each of the 11 emulators passed every assigned small example below. Scalar, storage, calls and suspension are **counts per target**. Hosted values are records in [the P18 reference file](../target/portable-baseline/phase8k/reference/reference.json),  Hosted suspension traces are separate. A zero in the table gives no evidence for that mode.

| Language | Scalar | Storage | Calls and handlers | Suspension | All feature assignments | Hosted values | Original assignments | Pending original IDs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| JavaScript | 13 | 7 | 4 | 9 | 363/363 | 19 | 410/410 | 53,451 |
| TypeScript | 13 | 7 | 4 | 9 | 363/363 | 19 | 410/410 | 53,459 |
| Lua | 9 | 4 | 4 | 2 | 209/209 | 13 | 0/0 | 58 |
| Luau | 9 | 4 | 4 | 2 | 209/209 | 13 | 0/0 | 58 |
| Python | 8 | 4 | 4 | 4 | 220/220 | 13 | 55/55 | 795 |
| GDScript | 9 | 4 | 1 | 1 | 165/165 | 10 | 11/11 | 508 |
| Pascal Script | 12 | 4 | 1 | 0 | 187/187 | 14 | 11/11 | 15 |
| **Total** | **85** | **43** | **26** | **28** | **2,002/2,002** | **118** | **908/908** | Shared inventories |

The [per-language plans](../examples/console-gc/conformance/) give exact names and assignments. [feature_sources.py](../examples/console-gc/feature_sources.py), [Probes.cs](../examples/console-gc/features/Probes.cs) and [suspension.py](../examples/console-gc/suspension.py) contain the small programs and expectations.

| Group | Which source behaviors were exercised |
|---|---|
| Scalar | All eight covered absolute value, divide, helper calls, logical AND, a loop, multiply-add and bounded recursion. JS/TS also covered heading, rounding, extrema, word math, elementary math and signed shift. Lua, Luau and GDScript added heading and rounding/root. Python added heading. Pascal added heading, logical shift, wrapping, integer division and the minimum quotient. |
| Storage | Every label covered `arrays`, `allocation`, `strings` and `unicode` using different language-specific layouts. JS/TS added numeric map, membership and set. |
| Calls | JS, TS, Lua, Luau and Python each exercised closure, dispatch, reversed-order-sensitive subtraction and exceptions. GDScript exercised a closure only. Pascal exercised an exception only. |
| Suspension | JS/TS each exercised `stream`, `later`, `immediate`, `reject`, `checkpoint`, `twice`, `nested`, `cleanup` and `override`. Lua/Luau exercised yield and a nested call. Python exercised stream, await, nested delegation and cleanup. GDScript exercised a signal. All 28 hosted traces matched the selected guest protocols. |

### Per-target results

The five numbered columns are **passed checks including controls**. Scalar and originals are P18. Storage, calls and suspension are P16. The last column counts original **assignments**. Each row additionally has 182 small example passes. For the actual guest response, read `phase8k/emulator-<id>/{features,conformance}/reports/summary.json` and `phase8j/emulator-<id>/{storage,calls,suspension}/reports/summary.json`. These include image identities, channels and individual case verdicts. The [target catalog](../examples/console-gc/targets.json) also defines CPU, ABI and SDK image names.

| ID | Emulator and observed channel | Scalar | Storage | Calls | Suspension | Originals | Original assignments |
|---|---|---:|---:|---:|---:|---:|---:|
| ds | DeSmuME memory | 91 | 55 | 40 | 42 | 308 | 256 |
| gba | mGBA libretro state | 93 | 56 | 41 | 43 | 78 | 44 |
| md | Genesis Plus GX RAM | 93 | 56 | 41 | 43 | 78 | 44 |
| psx | PCSX ReARMed RAM | 91 | 55 | 40 | 42 | 72 | 44 |
| gc | Dolphin log | 91 | 55 | 40 | 42 | 308 | 256 |
| wii | Dolphin log | 91 | 55 | 40 | 42 | 72 | 44 |
| wiiu | Cemu log | 91 | 55 | 40 | 42 | 72 | 44 |
| 3ds | Azahar log | 91 | 55 | 40 | 42 | 72 | 44 |
| psp | PPSSPP log | 91 | 55 | 40 | 42 | 72 | 44 |
| vita | Vita3K log | 91 | 55 | 40 | 42 | 72 | 44 |
| n64 | ares screen grid | 91 | 55 | 40 | 42 | 72 | 44 |

The latest matrix's generic suite rows can show dashes because the local archive retained only selected files for those stages. A dash supplies no verdict. Use the per-suite summaries, `phase8k/observations.json`, `phase8k/sizes.json` and [coverage.json](../target/portable-baseline/phase8k/coverage.json) for the actual evidence. Individual symbol sizes omit shared callees, data and the SDK.

### Original programs and the independent numeric projection

[originals.py](../examples/console-gc/originals.py) and [output.py](../examples/console-gc/output.py) pair each script with its origin, expected output or assertions, export contract and guest record. P18 reported **8,594 observations across 908 assignments**. Look under `phase8k/languages/originals/{set-*,lines-*}/` for `origin.json`, `hosted.json`, `cases.bc.json`, `cases.ll` and `driver.c`. Several labels share sources.

* **JS and TS** each ran 124 unchanged Test262 scripts on DS and GameCube, and 18 of those on every other target. Each ran in default and strict modes. The hosted oracle used the Test262 harness. The guest linked a typed numeric SameValue comparator with optional literal message bytes. The TS path ran these same JS-compatible inputs through the TS loader. None of the eight dedicated TS fixture IDs earned a pass.
* **Lua and Luau** share the Luau frontend and a 58-file inventory. Neither extension has a required original yet. The evidence says nothing about a separate stock Lua implementation.
* **Python** ran `errors/{finally_then_crash,index_error,int_value_error,sys_exit_msg,system_exit_3}.py` on all targets. CPython and hosted Lumen supplied stdout, final diagnostic and exit code. File paths and traceback frames were excluded. These five came from 366 local scripts. The 434 CPython regression entries are still pending.
* **GDScript** ran `parser/features/while.gd`. The five lines 0 through 4 agreed with hosted Lumen and the recorded Godot output. There was no live Godot engine in the guest.
* **Pascal** ran `operators.pas`. All 23 lines matched the corpus output and hosted Lumen.

**Skipped, separately.** The older Test262 numeric extractor ran 88 of 53,575 files, 6,814 assertions per console, or 968 file/target assignments. It skipped 53,487 files per console. `phase8k/emulator-ds/consoles/reports/summary.json` records 31,494 needing harness, mode or negative handling, 21,982 outside the numeric subset, 10 with no executable assertions and one beyond the scalar adapter size limit. These are four groups per target, 44 in the broad run. A file can be skipped by that extractor and independently pass as an original. Neither projection results nor unassigned IDs are reviewed exclusions. [suites.json](../examples/console-gc/conformance/suites.json) pins the inventories. Every language has zero reviewed exclusions and an open release gate.

## What the compiler and runtime actually support

**General** below means a reusable mechanism within its stated contract. **Restricted** means that only a named subset is implemented. **Shape-specific** flags a restricted recognizer tied to an incidental program layout. **Unsupported** applies to the specified standalone path. **Unverified** means the available runs cannot decide. These assessments are a source audit. The existing [coverage script](../examples/console-gc/conformance.py) classifies assignments and pending inventories only. It does not yet publish a separate machine-readable operation assessment.

### Shared mechanisms

| Area and source | Assessment at the pause |
|---|---|
| LLVM and linking • [contract](../crates/lumen-llvm/src/contract.rs), [program manifest](../crates/lumen-cli/src/llvm/program.rs), [freestanding bindings](../crates/lumen-bind/src/freestanding.rs) | **General for declared signatures.** Typed pointers, alignment, import identity, explicit unwind policy, sections, export linking, sidecar requirements and trap locations are reusable. Native entries are declared in advance. A borrowed byte span is synchronous. Dynamic FFI, arbitrary callback signatures and language-wide module support do not follow from these tests. |
| VM services • [Cargo features](../crates/lumen-vm/Cargo.toml), [ABI](../crates/lumen-vm/src/aot_abi.rs), [context](../crates/lumen-vm/src/managed.rs) | **General for the ABI.** One `lumen-vm` crate supplies hosted defaults and selectively linked freestanding services. The temporary `lumen-standalone` crate was removed. Initialization, traps, math and heap services have separate features. Counted handles, explicit status, out-parameters, fallible allocation, GC, root transfer and checked context limits are reusable. No hosted interpreter or JIT is required on the managed target. The compiler runs on the host. |
| Storage • [arrays](../crates/lumen-vm/src/managed/array.rs), [records](../crates/lumen-vm/src/managed/record.rs), [maps](../crates/lumen-vm/src/managed/map.rs), [text](../crates/lumen-vm/src/managed/text.rs) | **Restricted.** Up to 64 doubles per array, 16 fields per record with a counted-reference bitmap, eight distinct keys per ordered map, 512 encoded bytes per text buffer. Text supports byte, code-point and UTF-16 unit policies. Most adapters prove a literal and its length. Runtime unit access and direct cycle/self-assignment tests do not establish source indexing, slicing, concatenation, formatting or nested collections. The compact test heap has 8 or 32 KiB slabs and a separate 4 KiB auxiliary arena. These are test budgets. |

The guard against a wrong framework method, uninitialized field, incompatible signature, wrong language key policy, callback after a borrow, or missing owner is a real semantic constraint. Retain these checks when removing recognizers.

### Frontend restrictions and paths to replace

| Frontend | Restricted behavior with guest evidence | Shape-specific or unsupported behavior |
|---|---|---|
| [JS](../crates/lumen-js/src/bytecode/shared.rs) and [TS](../crates/lumen-js/src/precompiled/closed.rs) | TS erasure feeds the JS compiler. Closed numeric module bindings, selected math, literal imports, UTF-16 length, zero-based dense arrays, fresh numeric Map/Set, parameter cells, numeric throws, selected generators and awaits. | [Script lowering](../crates/lumen-js/src/precompiled/script.rs) accepts declaration-free direct typed calls with numeric expressions and an optional literal tail. [Class lowering](../crates/lumen-js/src/bytecode/shared/class.rs) selects one numeric field with a verified constructor or a stateless method. [Shared lowering](../crates/lumen-js/src/bytecode/shared.rs#L349) matches a specific delegated-yield instruction window. Dynamic properties, array holes/growth, arbitrary receivers, iterators and promise assimilation remain open. |
| [Lua and Luau](../crates/lumen-luau/src/lang.rs) | Immutable local numeric targets, one-based dense numeric tables or literal-key dictionaries, byte length, parameter captures and direct nested yields. | [control.rs](../crates/lumen-luau/src/lang/control.rs) matches one local function, a protected closure with one captured number, literal error and flag-dependent returns. Its method path expects a fresh table and a particular definition/call sequence. Generic metatables, vararg/result-pack flow, mutable method lookup and original-chunk execution are unverified or unsupported by this path. |
| [Python](../crates/lumen-py/src/import.rs) | Closed globals, selected math, code-point length, literal dense sequences with integer indices and negative offsets, keyed maps, selected cells, generators, delegation and await. | [control.rs](../crates/lumen-py/src/import/control.rs) requires tightly shaped handlers and one plain class method. [output.rs](../crates/lumen-py/src/import/output.rs) folds side-effect-free compiler literals and emits observable writes. It supports a fixed `sys` import, immutable assignments, lists up to 64 literal elements, selected `len`, ASCII integer conversion, indexing, direct zero-argument procedures, exit and basic `try/finally`. Budget 4,096 statements and 16 active procedures. Five error scripts do not prove dynamic exception handling. |
| [GDScript](../crates/lumen-gdscript/src/image.rs#L829) | Static numeric functions, code-point lengths, dense arrays with negative offsets, literal dictionaries, a captured parameter and host signal wait. | Integer-output mode requires a stateless class with one method and a verified single integer `print` argument. The closure uses a lexical pair. Scene state, general variants, signals across arbitrary call graphs, source-level dispatch and handlers are unverified. |
| [Pascal](../crates/lumen-pascal/src/cli.rs) | Fixed numeric storage, UTF-16 length, signed word operations and [typed procedure output](../crates/lumen-pascal/src/cli/output.rs). Integer lowering handles wrapping, logical shift and proven nonzero constant divisors, including minimum integer divided by minus one. | `caught` matches one declaration and a particular protected branch, exception pair and alternate result. Stream mode expands direct procedures to depth 16, 4,096 instructions and 64 text parts. Branching stream programs, dynamic divisors requiring errors, arbitrary dynamic arrays and managed class graphs remain open. No assigned suspension example. |


## Execution modes, CI and failure evidence

### Other successful checks, with their limits

* **Host and compiler.** `phase8k/logs/p18-{workflow,plan,runner,cli,merge}.log` records workflow lint, the plan audit, 104 runner tests, the combined console CLI, 118 hosted references and 19 scalar refusal cases. Isolated CLI checks passed for `py,llvm-stream`, `pascal,llvm-integers` and `pascal,llvm-stream`. A Python `set__msg_callback` naming warning remained in `sslm.rs`. P16 had 98 runner tests. P15 separately passed isolated JS number-map compiler profile, six hosted JS collection tests and VM table, number-map, prefix-sum and combined-storage suites of 66, 67, 54 and 77 tests. See `phase8i/{logs,profiles}/`. Earlier default VM, embedded GC and optional profile counts are in the [log](portable-runtime-progress.md#one-vm-crate). No fresh whole-workspace result is claimed.
* **Freestanding link.** [profiles.py](../examples/console-gc/profiles.py) inspects feature trees, ELF dependencies and execution. Historical Linux x86-64 numeric links had no allocator, interpreter, compiler or OS dependencies. Target tests use [check.py](../examples/console-gc/check.py), [native.py](../examples/console-gc/native.py) and SDK links. CPU-model and symbol checks verify contracts, not actual device behavior. A managed image deliberately contains selected VM heap helpers. A target archive can contain more optional code than the linker keeps.
* **Size and resource evidence.** The matched Phase 4 size-optimized array control added 12,644 bytes on DS and 15,024 on GameCube. Peak requested heap was 8,580 and 33,156 bytes respectively. In Phase 7x the corresponding combined-service text deltas were 15,228 and 18,636 bytes. P15 measured five numeric map helpers totaling 4,216 bytes and the sum helper 240 bytes on DS. P18's five Python entry bodies measured 56–148 bytes each there and Pascal's operator entry measured 1,236 bytes. These measurements have different baselines and exclude different costs. They do not predict a game's memory use. See `phase34/`, `phase7x/`, `phase8i/sizes.json` and `phase8k/sizes.json`.
* **Earlier SDK and ABI runs.** Phase 0 repeated the 37-export baseline. Phases 1–3 exercised native imports, alignment, math, traps, state, JS module initialization and failure, typed SDK calls and a forced Python recursion trap mapped to line 4 on all targets. Python guest retry/cycle cases exercised the guard directly. The broader P9 run retained 16 images apiece for DS/GC and 13 for each other target. Its `emulator-<id>/{consoles,contract,game,interop,trap}/reports/summary.json` files include language smoke tests, scene/record cases, projected Test262, GC controls and the mixed fixture. DS/GC also passed 30 dedicated managed array checks each, including refusal points at both optimization levels. The other nine ran storage probes but did not run that separate matched array experiment.
* **Optional interpreter and reload.** [Phase 11](portable-runtime-progress.md#phase-11-optional-replacement) passed 24 checks each on DS and GC, comprising seven packed, eight replacement and nine setup checks, plus detection of one deliberate failure per platform. The test links a native caller with a numeric, single-frame package, validates identity, budgets, safe-point publication and retention of old generations. This does not exercise general language bytecode, runtime fallback or an Ember reload path.

### Expected failures, regressions and missing evidence

| Classification | Evidence and consequence |
|---|---|
| Expected compile refusals | The 19 P18 scalar negatives are in `phase8k/logs/p18-ref-<language>.log`. The 58 original-adapter refusal records in `phase8k/languages/originals/rejections/` comprise JS 15, TS 15, Python 14, Pascal 5 and GDScript 7. They include shadowed or mutated bindings, dynamic operands, unsupported effects, invalid imports and zero divisors. They are separate from passed programs. |
| Expected managed refusals | `phase8j/languages/{storage,calls,suspension}/<language>/*.txt` records 29, 22 and 17 cases respectively. Examples include `absent-key`, `read_spare_slot`, `delegate_pair`, `dispatch_flip`, `uses-this`, `conditional`, `delegated-cleanup`. Some represent valid programs blocked by narrow lowering. A future general fix should turn those into positive tests while preserving true semantic errors. |
| Scalar-only diagnostics | `phase8k/logs/p18-prepare-<language>.log` also contains scalar rejections for programs subsequently assigned to the managed compiler. For example, Lua string length needs `Len`. An unsupported scalar attempt is not a failed managed run. There is no automatic interpreter fallback. |
| Deliberate fault and artifact tests | P9 caught the GC and SDK injected fault on each platform. See `phase9/emulator-<id>/negative.json` and `negative-sdk.json`. In P13, withholding Python scalar or TS originals on GBA failed the corresponding stages while preserving 73 scalar or 20 original passes. In P16, withholding JS calls or Python suspension separately failed those stages, preserving 22 and 24 other exports. See `phase8h/logs/` and `phase8j/partial/`. These are deliberate failed runs. |
| Earlier genuine failures, corrected in the indicated runs | `phase5/before-{psx,md}/` documents the MIPS I delayed load and 68000 multiply/address-width problems. `phase6/before-{wiiu,n64}/` covers CR instructions and N32 word extension. `phase7/before-bank/` records 28 of 29 suspension cases failing per target before the activation and frame shared a slab class. Phase 8f exposed dropped dynamic frame indexing in the 68000 decimal formatter. Phase 9 exposed a PC-relative metrics store and GBA internal RAM overflow. Affected emulator reruns passed after the fixture/backend changes. Keep the disassembly and ABI guards. |
| Still failing by design | [P18 release log](../target/portable-baseline/phase8k/release.log) and `phase9/{gate,release}.log` refused incomplete coverage or physical evidence. Pending IDs are untested or unclassified, not a measured compiler failure count. The later partial archives also lack full release evidence. |
| Unverified | GitHub-hosted end-to-end execution, the separate ARM64-host replay, full native reference inventories, unchanged Ember gameplay, and physical-device results on every target. No supported device or debug bridge was available for this workstream. [P9 hardware report](../target/portable-baseline/phase9/hardware.json) says **Emulator only** for all 11. `device-<id>/capture.template.json` files are blank templates for old images. Do not treat them as captures or reuse their identities for new binaries. |

### Workflow state

[consoles.yml](../.github/workflows/consoles.yml) is configured for matching pull requests, pushes to `main` and manual dispatch. The following describes the checked-out YAML. Its local syntax and runner checks passed, but execution on GitHub remains unverified.

1. `tools` builds and uploads the shared CLI, console Test262 runner, contract example and package producer. `optional-exports` checks isolated CLI profiles. `checks` audits pinned source inventories, compiler and VM features, dependency isolation and harness behavior. Rust, pip, suite tree and platform SDK caches are separate.
2. `languages` creates eight independent, fail-fast-disabled preparations. Each prepares its source, hosted values and relevant portable bitcode, ABI reports, negative records and original scripts. [managed_inputs.py](../examples/console-gc/managed_inputs.py) checks identities and digests before reuse. These jobs share a compiler binary, so a failed shared tools build can block them all.
3. `emulator` has 11 fail-fast-disabled jobs. Each consumes available language artifacts, emits target objects, links and boots SDK test images. A language failure can leave other languages runnable. An SDK or emulator failure can affect a whole target. This is an eight-by-eleven **result matrix** implemented with two job matrices. There are no 88 isolated language/platform runners. Vita selects Ubuntu 26.04, the other main jobs Ubuntu 24.04. WSL used local SDK and emulator path overrides, particularly for Vita, PSX and Mega Drive.
4. `summary` always attempts to collect `emulator-*` and publish `console-coverage`. Missing required evidence fails. It runs `conformance.py --matrix` without `--release`, so a green required set can coexist with pending inventories. `gba-arm` separately replays already built GBA images with ARM64 mGBA on `ubuntu-24.04-arm`. The other ARM guests still use the ordinary host matrix. `hosted_test262` and `device_metrics` are optional dispatch inputs. The former is a hosted VM run and the latter only prepares physical test evidence.

## Next general-purpose work, in priority order

These are handoff recommendations only. No additional implementation, builds or scheduling are in progress.

1. **Start from unchanged programs and capture the first failing operation.** Record the language, input digest, entry, source line or instruction offset, actual diagnostic, operation, ABI and selected execution mode. Group failures by missing semantics. Keep a separate status per language and operation using general, restricted with exact limits, unsupported, unverified or inapplicable with a reason. Keep the existing guest verdicts. The candidates below were reviewed as source only, so the proposed pressure points are hypotheses, not observed first failures.
2. **Fix managed value flow once in the VM compiler.** Extend the existing block and liveness analysis with owner, alias, byref, type and layout information. Model ownership transfer at joins, loop exits, repeated allocations, calls, returns and exceptional edges. Replace the blanket backedge rejection and the single-owner byref shortcut when proven safe. Keep the scalar no-allocation path. Exercise two aliases, mutation on one branch, nested loops, a returned reference, an exception in a callee and forced GC or allocation refusal in combination.
3. **Generalize storage and strings on those lifetimes.** Use checked target budgets for capacity and growth. Implement typed and reference-bearing elements, iteration and nested structures through the shared heap. Distinguish holes, missing keys, negative indices, key equality and exception policy by language. Reuse the string core for dynamic indexing, slicing, concatenation, comparison, search and formatting. Retire the insertion-site and literal-index shortcuts wherever the general path can represent the same operation.
4. **Compose real calls, handlers and resumable graphs.** Derive receiver, layout, signature, captures, handler regions and continuations from resolved code and data flow. Replace fixed AST lists, the 14-instruction catch, bridge windows and fixed async offsets. Preserve exact framework and ABI identity. Carry owned results through calls and suspension. Route script output through general value and exception lowering as it becomes available, removing the duplicate restricted evaluators.
5. **Verify an integrated snapshot after explicit resumption.** Compare each unchanged program and independent variants against a hosted oracle. Vary types, data, branch direction and call sites. Include composition and negative cases, inspect linked dependencies and run native images first on DS and big-endian GameCube. Preserve the existing 11-target milestone checks. Batch source changes and regressions before validation under the repository limits. Defer additional platforms, reload features and optimization unless they block this path.

| Unchanged candidate for the next diagnosis | Why it matters |
|---|---|
| [JS Particle](../crates/lumen-js/tests/ts_fixtures/jsdoc.js) and [TS Vec](../crates/lumen-js/tests/ts_fixtures/vec.ts) | Multiple initialized fields, mutating methods, return of a new instance and an indexed array loop. |
| [Lua-compatible closure cases](../crates/lumen-luau/tests/conformance/closure.luau) and [Luau explicit instantiations](../crates/lumen-luau/tests/conformance/explicit_type_instantiations.luau) | Escaping mutable captures, table contents, function identity, receiver binding, varargs and multiple returns. Keep the shared frontend provenance visible. |
| [Python strings and lists](../crates/lumen-py/tests/py/builtins/strings_lists.py) | Dynamic string methods, split results, search, Unicode and composed output. |
| [GDScript range and iteration](../crates/lumen-gdscript/tests/conformance/parser/features/for_range.gd) | Range, array, vector and Unicode iteration with multiple output types. |
| [Pascal arrays](../crates/lumen-pascal/tests/scripts/arrays.pas) | Nonzero lower bounds, fixed versus dynamic copies, nested indexing and array arguments. |
| External Ember examples `D:/Sources/ember/examples/bounce/scripts/Bouncer.cs` and `D:/Sources/ember/examples/spacefight/scripts/Rules.cs` | Reference lists, receiver state, mixed-width structs, vector math and host bindings. Preserve the original gameplay source. Treat engine calls as explicit boundary requirements and keep services in Ember. |
