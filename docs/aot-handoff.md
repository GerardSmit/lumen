# Standalone LLVM AOT across Lumen

17 December 2026 · Source checkpoint `4d97ac10` · Paused for review

The two owner reports were written before the checkpoint, on a working
tree based on `a41a2963`. The commit includes the unverified S38 work.
No prior result qualifies the whole commit. The three handoffs stay local.

**No language has cleared the standalone release criteria.** Shared storage,
calls and suspension work for selected programs on eleven emulators. The
principal gap is composing those operations with different types, control
flow and lifetimes. An example can pass on every target while a second
field, a loop or a different compiler-generated method body breaks lowering.

This combines the [LLVM and CIL handoff](llvm-handoff.md) and the
[emulator coverage handoff](emulator-coverage-handoff.md) with an
[independent source audit](#independent-source-audit). Both chats paused.
No new compilation, tests or benchmarks were run for this review.

**Decision for the next batch:** address ownership across managed loops
and calls first. All eight frontends can benefit. Start with an unchanged
program that combines storage, mutation and control flow. Keep the existing
numeric backend, typed host imports, shared VM heap and optional services.
Avoid adding another recognizer for a single source or instruction pattern.

See the [implementation design](#how-to-implement-general-purpose-aot)
and [per-language acceptance cases](#acceptance-cases-for-every-frontend).

## What ran

### Windows LLVM and CIL

The [Windows ledger](llvm-handoff.md#evidence-ledger) ends at S37. These
results are independent of the WSL emulator snapshots below.

| Execution path | Recorded evidence | Interpretation |
|---|---|---|
| Compiler and VM | Four dependency audits, 21 selected LLVM tests and 64 VM checks passed. CIL dev selections passed 128 and 48 checks, optimized hosted CIL passed 254. | Selected profiles and suites. Enabling LLVM does not prove a method entered native code. |
| Hosted C# | Twelve numeric bitcode or linked-library runs matched CoreCLR with no recorded resumes or guard failures. | Applies to those numeric kernels only. |
| Hosted official .NET Unsafe | 129/129 rows passed. All 73 entry methods entered LLVM. Two batches also recorded 881,370 interpreter resumes including harness activity. | Compiled entry and completion entirely in native code are separate claims. The counters do not localize every exit to a test method. |
| Standalone C# | 25 numeric checks across Windows x64 and emulated DS/3DS passed. The S37 RuntimeLab comparison also recorded 1,152 matching native probe comparisons. | Evidence for arithmetic, numeric structs and update kernels. No complete gameplay or general managed application was demonstrated. |
| Outstanding hosted failures | `reflection/Tier1Collectible` hit unsupported Reflection.Emit in all four modes. The allocation diagnostic recorded 18 unexpected allocations. | Keep these separate from reference failures, filtered suites and native guest coverage. Dynamic code generation requires an explicit standalone policy. |

### Console emulator coverage

The [emulator handoff](emulator-coverage-handoff.md) provides the per-target
breakdown, archived logs, deliberate failures and input provenance. The
P18 source copy predates subsequent CIL, VM and manifest edits. No single
tested commit represents the combined checkout.

The [Phase 8k summary](portable-runtime-progress.md#L833) and local
`target/portable-baseline/phase8k/{matrix.md,release.log}` supersede the
earlier 1,958 figure. The report combines fresh and reused evidence.
Feature and original columns count **program–target assignments**.
Pending counts are inventory items. Dividing one by the other would give
a misleading completion percentage.

| Frontend | Feature passes / assigned | Original passes / assigned | Pending upstream | Original coverage per emulator |
|---|---:|---:|---:|---|
| JavaScript | 363/363 | 410/410 | 53,451 | 124 on DS and GameCube, 18 elsewhere |
| TypeScript | 363/363 | 410/410 | 53,459 | Same Test262 distribution via TS |
| Lua | 209/209 | 0/0 | 58 | None assigned |
| Luau | 209/209 | 0/0 | 58 | None assigned |
| Python | 220/220 | 55/55 | 795 | Five |
| GDScript | 165/165 | 11/11 | 508 | One |
| Pascal Script | 187/187 | 11/11 | 15 | One |
| C# via CIL | 286/286 | 11/11 | 12,935 | One |
| **Total** | **2,002/2,002** | **908/908** | | **All eight release gates open** |

The separate numeric Test262 adapter reports 968 assignments from 88 files.
Keep those separate from original script runs. The release command refused
qualification. A blank cell records missing evidence. These results establish
neither physical hardware behavior nor a clean run of the current worktree.
[Packed numeric bytecode and reload](portable-runtime-progress.md#L619)
ran separately on DS and GameCube. They provide no fallback credit for AOT.

| Evidence | What it establishes | What remains open |
|---|---|---|
| P18, Phase 8k | 1,005 scalar and 1,276 original-suite checks passed on 11 emulators with no skips or errors. Host records include 104 runner tests, 118 comparisons and 19 scalar refusal cases. | Reused P16 target archives and older managed and projection evidence. |
| P16, Phase 8j | 607 storage, 442 call and 464 suspension checks passed across the 11 targets. | No integrated rerun against the later compiler. |
| P9, Phase 9 | Last broad integration recorded 149 positive images, 4,308 positive checks, 44 projected skip groups and 22 detected injected failures. | Older inputs. Deliberate negative tests and earlier corrected backend failures are [listed separately](emulator-coverage-handoff.md#expected-failures-regressions-and-missing-evidence). |
| Release | The coverage gate rejected missing evidence as intended. | Full upstream suites, unchanged Ember gameplay, physical consoles, ARM64 host replay and GitHub-hosted end-to-end execution remain unverified in this evidence. |

These suite totals include controls and overlap with the assignment counts.
Do not add them. The 11 CIL original passes all exercise `fnptr.cs`. The TS
originals are JS-compatible Test262 inputs. No TS-specific original fixture
passed in this inventory. Lua and Luau share a frontend and have no original
program assignment here.

## Independent source audit

The findings below describe the named standalone paths. Hosted VM and JIT
support can be broader. A restriction in one path does not prove that every
alternative rejects the program. The variations below are proposed probes,
not executed failures. I found restrictive recognizers, without evidence in
the inspected paths of returning canned answers for named tests.

### Shared limits that affect multiple languages

**First blocker to address when work resumes:** the [managed emitter](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed.rs#L638)
rejects any instruction targeting itself or an earlier instruction. This
happens before the operation is resolved. Even allocating an array once
and reading it in a loop hits this rule if the loop reaches this emitter.
The [16 owner slots](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed.rs#L181)
track allocation sites. Repeating a site safely needs explicit lifetime and
cleanup handling. Separate scalar-loop and array passes miss this combination.

| Mechanism | Reusable today | Where generality stops | Next variation to exercise |
|---|---|---|---|
| Text | [Runtime](../crates/lumen-vm/src/managed/text.rs#L69) and [ABI](../crates/lumen-vm/src/aot_abi.rs#L227) expose creation, length, unit access, concatenation and equality. | The [managed emitter](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed.rs#L517) emits creation and length. I found no emitter call to the other three helpers. The buffer limit is 512 encoded bytes. | Join two runtime inputs in a callee, compare across a branch and read a non-ASCII unit under the frontend's indexing rules. |
| Arrays and maps | [Checked vector access](../crates/lumen-vm/src/managed/array.rs#L47) and [shared ordered maps](../crates/lumen-vm/src/managed/map.rs#L7) | Fixed binary64 elements and map values. The [inline allocation check](../crates/lumen-vm/src/managed.rs#L175) and [512-byte tail](../crates/lumen-vm/src/heap/inline.rs#L9) allow 64 doubles. The [map constructor](../crates/lumen-vm/src/managed/map.rs#L44) caps capacity at [eight](../crates/lumen-vm/src/table/ordered_map.rs#L25). | Pass a collection of records through a helper, grow it, retain an alias, then iterate and mutate it. |
| Ownership and control flow | [Managed lowering](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed.rs#L622) tracks allocations and checks failure. | List growth requires straight-line code. Dense element proofs and constant keys cover selected accesses. Managed graph inputs require doubles. | Append inside a loop with a branch and an early return. Check cleanup on allocation failure. |
| Calls and records | [Versioned ABI](../crates/lumen-vm/src/aot_abi.rs#L21) identifies signatures and reference fields. | Two argument lanes, 16 fields and 32 call levels in this profile. These are ABI constraints, distinct from source-pattern matching. | Pass mixed values and references through a receiver and a captured callback. |
| Suspension | [Shared resume emitter](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed/suspension.rs#L1) preserves live numeric slots. | Arbitrary live references need typed frame storage. The cleanup path restricts generator yields. | Keep an object alive across multiple pauses and take both normal and exceptional exits. |

### Frontend restrictions

| Path | Source evidence | What the passing case leaves open |
|---|---|---|
| C# collections and text | [Array and string adapter](../crates/lumen-cil/src/llvm.rs#L640), [list](../crates/lumen-cil/src/llvm/list.rs#L57), [map](../crates/lumen-cil/src/llvm/number_map.rs#L29) | One-dimensional double arrays, selected `List<double>` and `Dictionary<double, double>` calls with default construction, metadata strings and the framework length getter. Struct elements, string keys and reference values need typed storage and ownership. |
| C# async and exceptions | [Protocol matcher](../crates/lumen-cil/src/llvm/protocol.rs#L28), [task](../crates/lumen-cil/src/llvm/task.rs#L35), [control](../crates/lumen-cil/src/llvm/control.rs#L52) | Exact opcode counts and positions, four state fields, `Task<double>`, a single typed catch in the handled-return path and one double capture in the delegate path. Change build configuration, introduce locals or add another await to challenge the proof. |
| JavaScript and TypeScript | [Class layout](../crates/lumen-js/src/bytecode/shared/class.rs#L15) and [numeric collections](../crates/lumen-js/src/bytecode/shared/number_map.rs#L25) | Single-class field or method layouts exclude inheritance and decorators. Direct recognized collection calls and bounded insertions leave dynamic lookup, mixed values and mutation in loops open. |
| Lua and Luau | [Protected call](../crates/lumen-luau/src/lang/control.rs#L17) | A local function, single capture, numeric comparison, literal error and success flag. Returning the error payload, multiple statements or yielding need broader handling. |
| Python | [Caught return](../crates/lumen-py/src/import/control.rs#L17) | One protected block with a guarded default ValueError, one unbound catch and direct argument returns. No cleanup or exception inspection in this path. |
| GDScript | [Suspension adapter](../crates/lumen-gdscript/src/image.rs#L961) | Static coroutine, required arguments and no nested prototypes. The adapter explicitly maps await and numeric addition. Instance state across signals remains unproven. |
| Pascal Script | [Array construction](../crates/lumen-pascal/src/cli.rs#L295) | Fresh local initialization and zeroed floating templates. Live resize, alias-preserving copies and branches through initialization need separate lifetime and value semantics. |

Preserve binding identity, type safety, overflow checks and language-specific
semantics. The brittle part is inferring behavior from incidental instruction
positions or one syntax tree. Budget limits need documented profiles and
failure behavior. Removing checks alone would introduce incorrect execution.

### C# numeric exports and managed exports have different limits

The [numeric graph](../crates/lumen-cil/src/llvm.rs#L170) can pass dense
numeric structs by value or borrow. It rejects recursive graph edges,
managed frame requirements, handlers and runtime generic lookups. Its
64-level and 256-method bounds are separate from the managed callback ABI.
The [private kernel frame](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/kernel.rs#L6)
has a 16 KiB limit per method. A successful vector export therefore says
little about a list of vectors stored on a managed object.

The [closed generic resolver](../crates/lumen-cil/src/llvm/exact.rs#L19)
and [collection identity checks](../crates/lumen-cil/src/llvm/collection.rs#L1)
are worth keeping. Proving which framework method is being called prevents
a user-defined lookalike from being compiled with the wrong semantics.
The missing step is carrying the resolved element layout, references,
equality and lifetime through the operation instead of fixing them to double.

### Original programs can still take narrow paths

* The [Python stream adapter](../crates/lumen-py/src/import/output.rs#L50)
  evaluates selected closed operands, including indexing, using the host
  interpreter during compilation. It [emits diagnostics and status](../crates/lumen-py/src/import/output.rs#L192)
  for known errors. The five original error scripts establish observable
  output for those inputs. They do not establish guest exception handling
  for input supplied after compilation.
* The [Pascal stream adapter](../crates/lumen-pascal/src/cli/output.rs#L81)
  expands proven procedure calls with a budget. Keep the shared
  [writer](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/stream.rs#L1)
  while routing values through ordinary control flow and calls.
* The [unapplied Luau draft](emulator-coverage-handoff.md#work-stopped-before-integration)
  under `target/portable-p19-preview/` specializes a restricted AST into
  assertion events. It has no test credit. Leave it out of the integration
  and exercise real receiver calls, varargs and multiple returns instead.

For these paths, change a value **after** compiling the module. Compare
output, effects and failure behavior with the hosted implementation without
recompiling. This distinguishes dynamic execution from constant evaluation.

## How to implement general-purpose AOT

This section proposes changes. The audit above describes current behavior.
Here, general means that the same lowering handles different types, input
values, branch shapes and callers within a documented target profile. It
does not require runtime code generation. A closed application can still
create objects, read external values and select a method at runtime.

### 1. Make one managed loop work end to end

Start with this C# example alongside the unchanged [array algorithms](../crates/lumen-cil/tests/cs/arrays/array_algorithms.cs).
It isolates the loop restriction while using the existing double layout.
The expected results below are derived from the source, not measured.

```csharp
static double Sum(double x, double n)
{
    var values = new double[2];
    var alias = values;
    double sum = 0;
    for (int i = 0; i < n; ++i)
    {
        int slot = i & 1;
        if (i != 1) alias[slot] += x;
        sum += values[slot];
    }
    return sum;
}
```

Invoke one binary with `(2, 0)`, `(2, 1)`, `(2, 4)` and `(-1, 4)`.
Expect `0`, `2`, `8` and `-4`. For four iterations the reads are
`x, 0, 2x, x`. The two names must observe the same storage. Keep the
loop intact in at least one diagnostic build and inspect the emitted
control flow. If an earlier translation gate rejects this method, record
that first diagnostic too. Do not recognize this particular loop.

1. Reuse [register analysis](../crates/lumen-vm/src/bytecode/jit/analyze.rs)
   and [Flow::edge](../crates/lumen-vm/src/bytecode/jit/llvm/scalar.rs#L493).
   Resolve managed effects before lowering. Include normal, exceptional,
   loop and resume successors. For each live value track its representation,
   possible owners, whether it owns or borrows, and an interior reference's
   base and offset. Compute incoming facts to a fixed point before emitting
   blocks. A first predecessor cannot decide a loop header's final layout.
2. Pass the selected value and its ownership state as block arguments.
   At a join of two different owners, transfer the selected one and release
   the unselected owner's last live count on its own edge. If one path has
   no value, carry an explicit empty state. A borrowed alias never releases
   its base. Keep the base live until every borrower is dead.
3. Replace the unconditional backedge rejection in
   [emit_managed](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed.rs#L600)
   with cleanup on individual edges. In this example the vector survives
   the backedge and is released once on exit. For allocations inside the
   loop, release dead temporaries each iteration. When replacing a live
   handle, acquire the new value successfully before dropping the old one.
   Protect values that escape through a return, stored field or closure.
4. Keep an owner rooted across allocation, callbacks and collection. Recompute
   borrowed addresses from the owner after a grow or other invalidating call.
   Preserve the old binding on failed construction, leave host output untouched
   on failure and clean up exactly the values acquired on that path.
5. Add variants with two source arrays selected by a branch, allocation inside
   the loop, early return, an exception in a callee and forced allocation
   refusal. Check both the result and outstanding owners after cleanup. Verify
   the same control-flow implementation through a second frontend.

### 2. Carry typed values through shared storage

Extend [ManagedOp](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/managed.rs#L39),
the [ABI declarations](../crates/lumen-vm/src/aot_abi.rs) and the existing
[payload trace and clear paths](../crates/lumen-vm/src/managed.rs#L54).
Keep host compiler metadata out of the target image. Emit compact descriptors
for reachable layouts only, using target sizes, alignment and byte order.

| Missing behavior | Shared implementation | Observable requirement |
|---|---|---|
| Arrays of integers, structs, strings and references | Resolve element size, alignment, signedness, field offsets and reference map. Use checked length × stride arithmetic. Reuse the current numeric helper when the element is a double. Trace and clear reference slots including nested structs. | A copied value struct is independent. Two references to the same object observe mutations. A bounds failure cannot overwrite the next element. |
| Growing lists and nested collections | Separate logical length, capacity and backing storage. Grow on demand under the context budget. Copy initialized elements with their ownership rules, then publish the new buffer. Use the same indexing and iteration operations for ordinary loops and recognized library methods. | Append inside a branch and loop, retain an alias, grow across the initial capacity and inject failure during resize. The old contents remain valid on failure. |
| Maps and sets with nonnumeric keys | Reuse the ordered table. Pass the resolved hash, equality, ordering and missing-key behavior for each key type. Supply a typed value layout or membership only for sets. Lower lookup, insert, replace, delete and iteration independently of insertion-site count. | Distinct objects with equal text keys resolve correctly. Replacing a reference releases the old value. Preserve each language's treatment of NaN, signed zero, absent keys and iteration order. |
| Classes, records and object identity | Derive layouts from resolved types or runtime shapes. Run observable constructors in source order. Store fields using the same typed operations as array elements. Keep a stable handle when an object escapes. | A constructor with a side effect runs once. A returned object, an alias stored in another object and an interface call see the same updated field. |

Keep inline storage for small objects. Add a checked, feature-gated backing
allocation for larger payloads using the same heap accounting and tracing.
Encode intentional fixed limits in a named target profile. Distinguish an
unsupported representation at compile time from runtime budget exhaustion.
Exercise both sides of 8 keys, 16 fields, 64 doubles and 512 text bytes.
Do not silently truncate, switch to an interpreter or raise all limits globally.

### 3. Connect runtime text operations to each language

* Add typed operations for unit access, concatenation and equality to the
  existing managed emitter. Resolve the actual operator or framework call
  in the frontend. Route it to `StringUnit`, `StringConcat` or `StringEqual`
  when the helper contract matches. Borrow inputs, check status, and register
  ownership of a newly allocated result only on success. A user-defined
  `get_Length` or overloaded addition must retain its own behavior.
* Add shared slicing and search over the VM string core. Derive prefix,
  suffix, split and replacement from those operations. Use a checked
  builder for interpolation and joining. Route numeric formatting through
  the language's chosen conversion and culture rules. Leave locale-dependent
  operations explicitly restricted until the required data is selected.
* Preserve byte strings for Lua, UTF-16 code units for C# and JS, and
  code-point indexing for Python. Carry index origin, bounds policy and
  result type separately. For example, C# indexing returns a character,
  JS bracket access may return undefined and Python accepts negative indices.
  Add lossless representation for unpaired UTF-16 units before claiming
  full C# or JS string coverage.
* Supply `A😀` and an embedded zero from the caller. The combined sequence
  has 6 UTF-8 bytes, 4 UTF-16 units and 3 code points. Compare length,
  indexing, slicing through a surrogate pair where permitted, equality,
  search miss and formatting against each hosted implementation. Repeat
  with empty input and a different value in the same binary.

### 4. Lower complete call graphs and language behavior

| Today’s restriction | How to generalize | Case that must work |
|---|---|---|
| Two double argument lanes and narrow returned values | Derive a signature from receiver, argument and result layouts, including borrowed, owned and byref positions. Keep the small numeric ABI as a fast path. Use typed arguments or a target-layout argument buffer for other signatures. Declare recursive groups before emitting their bodies and guard stack depth at runtime. | Return a record containing a reference from a helper with three mixed arguments. Recurse to a runtime-selected depth and fail safely at the configured budget. |
| Closed numeric generics and direct receiver proofs | Resolve concrete type and method arguments through the existing type system. Share code only for equivalent layouts and semantics. Pass type-specific operations through descriptors where required. Build reachable virtual/interface slots and closures from resolved methods. Guard dynamic receivers and preserve misses and user hooks through selected VM services. | Use the same generic function with a vector and a reference type. Select one of two interface implementations after loading the binary. Mutate a captured variable after its defining function returns. |
| Fixed catch windows and discarded errors | Build handler regions from IL or frontend metadata. Lower every potentially throwing call to success and exceptional successors. Route the payload to matching handlers, preserve rethrow identity and run cleanup once for return, break, throw and cancellation as required. Keep host resource failures distinguishable from language throws. | A nested call throws an object whose field is read in a handler. A finally block increments a counter once on each exit path. |
| Fixed async offsets and numeric live slots | Derive resume points from actual control flow. Spill only live values into typed, traced frames with continuation and handler state. Represent immediate completion, pending completion, failure and cancellation explicitly. Let the host schedule wakeups. | Keep an object live across two awaits, throw after resuming and execute cleanup. Change local variable order and compiler optimization level. |
| Closed script output and selected entry shapes | Extend the [program graph](../crates/lumen-cli/src/llvm/program.rs) to track reachable modules, initializers, exports and typed imports. Preserve initialization order, cycles, live bindings and failure state. Send computed values through the existing writer. Use a feature-selected dynamic operation when static binding cannot be proved. | Load two modules sharing mutable state, run initialization once, call them twice with different host inputs and compare exact output and side effects. |

For unresolved dynamic behavior, emit a source-located diagnostic naming
the operation, missing service and target profile. Treat unrestricted runtime
code generation, dynamic assembly emission and arbitrary source loading as
separate capability decisions. Record exclusions explicitly under the release
policy. Never precompute expected test output as a substitute for guest logic.

## Acceptance cases for every frontend

These are proposed additions to the [existing unchanged inputs](emulator-coverage-handoff.md#next-general-purpose-work-in-priority-order).
Each row exercises a shared mechanism and a language rule that must survive
lowering. Use real inputs first and retain smaller regressions for diagnosis.

| Frontend | Concrete program behavior to unblock | Change independently without changing the compiler |
|---|---|---|
| C# | Grow a `List<Vector2>`, update an element by copying it out and writing it back, then look up an entity by string and format a field. | Substitute a user-defined struct, vary the list length and dispatch through a second interface implementation. |
| JavaScript | Mutate two fields on an instance, iterate a sparse array and call a getter that changes a counter. | Supply a different receiver shape and distinguish a hole from an explicit undefined property. |
| TypeScript | Compile an actual TS generic function over an array of typed records with an optional property. | Instantiate with a second record layout and pass an absent optional field. Compare with JS semantics after type erasure. |
| Lua | Capture a mutable upvalue, call through a table and return both the success flag and error payload from a protected call. | Change the table method after construction, vary argument count and exercise multiple returns. |
| Luau | Run the unchanged explicit instantiation case using real calls, varargs and result packs. | Vary receiver and arguments at runtime. Verify result count and trailing nil values. |
| Python | Split a runtime string, mutate a list in a loop and inspect a caught exception from a nested call. | Change the separator, use a negative index and shadow a built-in to verify name resolution. |
| GDScript | Iterate a collection on an instance and preserve a field across a signal wait. | Use two instances and resume in reverse order through a test host, without adding game services to Lumen. |
| Pascal Script | Copy a fixed array, resize a dynamic array and pass a nested element by reference. | Change the lower bound and verify copy versus alias behavior after a write. |

**Evidence for closing an item.** Record the original input, first failing
operation, source revision, target, features, hosted result, guest result,
linked dependencies and remaining restrictions. Require runtime-varying input,
an independent source variant, a composed case and a negative case. Inspect
the linked image for unintended parser, interpreter or JIT dependencies.
Keep restricted fast paths only when equivalent to the general implementation
for their proven domain. Preserve valid semantic guards. Remove redundant
recognizers and report remaining limits even when every assigned example passes.

## Unverified work and integration risks

The [S38 changes](llvm-handoff.md#unintegrated-s38-changes) were never
compiled or tested. The class-initialization worker was interrupted. Keep
the working tree intact and review these interactions before reuse.

| Pending work | What to check on resumption |
|---|---|
| Class initialization, retry and helper ABI | Review parked initializers, cycles, failure publication and re-entry. [Grouped extension execution](../crates/lumen-vm/src/bytecode/jit/helpers.rs#L719) now returns a 64-bit exit word. Check all callers and reject incompatible cached images. Retrying must not repeat earlier effects. |
| Finally dispatch | Check normal leave and exceptional unwind separately. No current evidence shows a reduction in interpreter exits. |
| Private records, boxes and arrays | The [array planner](../crates/lumen-cil/src/translate/local_array.rs#L48) excludes sites at or before the last loop backedge and budgets 512 bytes per array and 2 KiB per frame. Check whether eliminating allocations changes the operations expected by managed lowering. This optimization cannot replace general collection storage. |
| Optional frozen CIL literals | Review interning, dependent handles, cross-heap references, accounting and teardown. This changes literal storage and does not establish additional portable string operations. |

## Recommended order after explicit resumption

1. Review the interrupted changes and record the precise source snapshot.
   Capture the first unsupported operation in [unchanged inputs for each
   frontend](emulator-coverage-handoff.md#next-general-purpose-work-in-priority-order),
   including [C# array algorithms](../crates/lumen-cil/tests/cs/arrays/array_algorithms.cs).
   Include Ember gameplay when available. Keep engine services in Ember.
2. Extend shared ownership and liveness analysis across loops, branches,
   calls, returns and error exits. Track aliases and byrefs. Preserve the
   allocator-free numeric path and test repeated allocation and cleanup.
3. Use those lifetimes for typed and reference-bearing collections, dynamic
   text, iteration and nested storage. Reuse existing helpers. Keep key
   equality, indexing and error behavior specific to the source language.
4. Replace fixed constructor, dispatch, handler and suspension patterns
   with resolved operations and typed frames. Migrate applicable frontends
   together and remove redundant evaluators.
5. After authorization, batch validation under one owner. Compare unchanged
   inputs and independent variants to hosted outputs, inspect linked
   dependencies, then run DS and big-endian GameCube before the eleven-target
   milestone. Track restrictions, unsupported cases and missing evidence
   separately from passes under the [release criteria](portable-runtime.md#language-coverage-targets).
