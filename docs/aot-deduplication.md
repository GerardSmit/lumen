# Sharing code and data in Lumen AOT builds

Design proposal · 17 December 2026 · [Portable runtime](portable-runtime.md) · [Test instructions](../examples/console-gc/dedup/README.md)

## Decision and scope

Use one language-independent strategy for standalone ahead-of-time (AOT)
programs. Compare existing LLVM and linker capabilities before building a
custom pass. Start with private, direct-call numeric functions. Preserve all
public symbols and observable identities. Keep aggressive linker folding
confined to experiments. The first release is opt-in. Measure the final
image before enabling any policy by default.

Lumen owns compilation, managed identity, runtime helpers and link requirements.
Ember supplies its own entry points, native imports, asset packaging and
budgets. Console code in Lumen remains test-only. Hosted assembly loading has
one independent memory fix below. JIT code caches, bytecode compression,
cross-process sharing and game asset deduplication are outside this change.

## What the current probes establish

The [runner](../examples/console-gc/dedup.py) exercised ARM946E-S code under
CPU emulation. LLVM 19 produced bitcode, llvmlite LLVM 22 emitted objects
and LLD 18 linked them. All four requested Lumen levels gave these results.
The runner selects LLVM speed for Fast, Balanced and Speed and LLVM size for
Size. Record the effective pipeline separately from requested settings.

| Deliberately redundant fixture | Default link | Safe ICF | Aggressive ICF | Calls checked across configurations |
|---|---:|---:|---:|---:|
| C# and Pascal | 92 B | 92 B | 72 B | 384 |
| JavaScript and TypeScript | 56 B | 56 B | 28 B | 432 |

These are file-backed allocated section sums for two tiny fixtures. They
exclude alignment gaps, BSS, stacks, heap, SDK and packaging. They predict
neither whole-game savings nor peak DS RAM. Identical code folding (ICF)
with LLD's aggressive option is a comparison only. Equal entry addresses
alone cannot prove correct semantics. Different addresses can hide a shared
body behind distinct stubs.

The linker discarded unused exports. Borrowed UTF-8 bytes pooled within
each JS and TS object. Two numeric literal patterns remained in the CIL
fixture. The loader returned one assembly ID and retained the second input
buffer. Reference generics, table access and reflection were rejected on
the tested export path. Their sharing remains unverified. Missing markers
do not establish general metadata trimming.

### MergeFunctions experiment · 17 December 2026

The [DS experiment](../examples/console-gc/mergefunc.py) found no `mergefunc`
in the LLVM 18 and 19 default O3 or Oz pipeline listings. Explicitly adding
the pass after combining exports gave no public savings while Lumen's
per-function section names were present. LLVM's [function comparator](https://raw.githubusercontent.com/llvm/llvm-project/llvmorg-19.1.1/llvm/lib/Transforms/Utils/FunctionComparator.cpp)
compares section names. The experiment deferred only fixture-generated
section names, then restored them for console emission.

| File-backed allocated bytes | Baseline | Merge before target optimization | Merge after target optimization |
|---|---:|---:|---:|
| JS and TS | 56 | 56 | 44 |
| C# and Pascal | 92 | 92 | 84 |
| C# integer mix | 76 | 76 | 60 |
| Private LLVM IR control | 92 | 68 | 68 |

These columns use LLVM 19 bitcode, the console LLVM 22 emitter and LLD 18
without linker ICF. Both merge columns defer generated sections for public
exports. The private control has no explicit section. All public addresses
remained distinct. Three JS/TS negations forwarded to one body. C# doubling
shared a body, while the trivial C# and Pascal identities stayed separate.
The private control retained two callers and one leaf. A matched LLVM 18
direct `llc` run reproduced the public savings without the console optimizer.
The objects lacked address-significance tables. Safe linker folding remains
a separate question.

Prioritize an opt-in late LLVM pass for the Size profile before a custom IR
pass. In production track compiler-owned sections explicitly, preserve user
placement and exclusions, and verify wrappers against the identity, stack,
debug and target gates below. The experiment uses controlled text fixtures.
It does not establish safety for arbitrary modules or a default policy.

## Implementation order

### 0. Make the evidence reproducible

Extend the existing runner before using it as a gate. Keep both report files
and add a schema version. Record the source revision and dirty fingerprint,
compiler and fixture digests, target triple, CPU, ABI, feature set, linker,
actual pass pipeline and options. Distinguish unsupported, untested, wrong
result, tool error, verified sharing and verified distinctness. A rejection
must match a known frontend diagnostic. Unexpected errors fail the run.

Replace the blanket strict requirement for identical public addresses with
per-case expectations. Introduce a private positive pair called from two
live exports, a near match differing in one operation, and a public pair
whose addresses are compared by a native caller. Keep the two callers
observable and prevent inlining for this control. Check actual resolved
call targets, surviving bodies and bytes alongside output values. Detect
inlining separately. A deliberately broken negative control must fail the
harness. Preserve the existing fixtures as historical comparisons.

### 0a. Decide whether a new pass is warranted

1. Reproduce the baseline twice with sharing off. Pin the producer, object
   emitter and linker per target. Record Lumen optimization, the LLVM pipeline
   selected in [Compiler::finish](../crates/lumen-vm/src/bytecode/jit/llvm.rs)
   and the additional target pipeline in [check.py](../examples/console-gc/check.py).
   Repeat with a matched LLVM toolchain where available. Treat incompatible
   toolchains as errors. Keep mixed-version observations separate from
   release evidence. Require deterministic output before comparing report-only
   against off. Fix nondeterministic build IDs, timestamps or paths first.
2. Save objects, section flags, relocations, visibility, linker maps and
   address-significance information such as ELF `.llvm_addrsig`. Verify
   independent function sections and whether the linker knows which symbols
   have observable addresses. Test one eligible private pair and one address-
   taken pair with the target linker. Absent evidence of address safety can
   explain zero safe ICF savings. Never fabricate that evidence.
3. Count eligible bodies and bytes after exclusions. Compare ordinary linking,
   verified safe ICF, LLVM `MergeFunctions` on the combined module when
   available, and both together. Inspect IR before and after each stage,
   including whether optimization has already inlined or deleted candidates.
   Record unsupported passes explicitly. Keep aggressive ICF as a separate
   diagnostic with address-insensitive fixtures only.
4. Choose the simplest option that passes the identity and size gates. If it
   already meets the goals, skip the custom body pass. Proceed to the program
   builder only with a documented missed opportunity, such as a recurring
   private body lost before linking or target-neutral work repeated per export.
   If there are no profitable candidates, stop after reporting and the loader
   fix. Graph work can still proceed for independently measured trimming wins.

### 1. Fix duplicate image retention independently

In [Universe](../crates/lumen-cil/src/metadata/resolve.rs), parse a borrowed
image and check identity before [promoting the buffer](../crates/lumen-cil/src/metadata/assembly.rs)
to metadata lifetime. Share the existing explicit-context validation path
where semantics agree. Preserve the default binder's documented resolution
rules. Specify and test conflicts before changing same-name behavior.
Never substitute by simple name or digest alone. Verify bytes on a digest
hit. Keep distinct assembly identities, statics, caches, initialization and
unload behavior across load contexts even when immutable image bytes match.

Test identical bytes from two paths, repeated loads, invalid bytes, a
same-name different image, version and public key differences, and private
contexts. Watch exact duplicate allocations during repeated loads. A single
ID is insufficient. Report host memory separately from target bytes.
Parse and compare through immutable borrows of the same owned buffer. Do not
reopen a file or borrow caller-mutable storage between validation and adoption.
Reject malformed images and drop duplicate inputs before returning. The
current accepted image uses `Box::leak` for static metadata references.
This fix does not reclaim that first image or promise reclamation on unload.

### 2. Establish the program graph and roots

The [CLI program driver](../crates/lumen-cli/src/llvm/program.rs) identifies
sources by canonical path, compiles each export, links the LLVM units and
defines start in language order. Preserve this order. A copy at another
path may have distinct observable state. Model source instance, logical
function, implementation body and final entry symbol as separate IDs.

Use one compilation-scoped registry. Let each frontend provide module and
instantiation identity, typed edges and root reasons. Reuse an existing
translation only for the same resolved instance, specialization, guards,
target and options. Preserve aliases requested under different export names.
Avoid mutating shared cached IR when assigning per-export names.

Mark exports, startup and shutdown, lazy initializers, live module effects,
callbacks, address-taken functions, indirect dispatch tables, native entry
points, exceptions, finalizers, reflection declarations, managed descriptors,
GC maps and reload slots. Trace data and code references to a fixed point.
Keep potentially observable targets when resolution is incomplete. Diagnose
unsupported open-world requirements in closed profiles. Preserve initialization
ordering, cycles, errors and side effects even for unused return values.
Prune unreachable definitions before expensive lowering where the graph is
complete. After rewriting, mark again and derive the final imports, helper
requirements and feature manifest from live code. Retain linker section GC.

### 3. Share eligible bodies once across frontends

Only if phase 0a calls for a custom pass, at the
[VM to LLVM boundary](../crates/lumen-vm/src/bytecode/jit/llvm.rs),
retain eligible optimized [IR functions](../crates/lumen-codegen/src/ir.rs)
until program-wide comparison. Collect module-local IDs and fixups before
calling define_local. The current per-unit LLVM link step cannot recover
discarded Lumen IR. Keep a streaming fallback for ineligible units and
single-export compilation.

Start at the [closed numeric graph](../crates/lumen-vm/src/bytecode/jit/llvm/scalar/numeric.rs)
and [kernel graph](../crates/lumen-vm/src/bytecode/jit/llvm/kernel.rs).
Both currently define locals immediately. Have them feed one program builder
that allocates local IDs across units, remaps calls and emits one LLVM module
for an eligible group before invoking the optimizer. The current CLI calls
`Compiler::finish` per unit and the linker rejects symbol conflicts. Merely
renaming two private functions to the same spelling will not share them.
Audit the existing hosted `hash_body` traversal for reuse. Its raw IDs are
local to a compilation and a cache hit cannot prove body equivalence.

Initially exclude recursive groups, indirect calls,
address escapes, mutable globals, managed references, trapping instructions,
unwind paths, suspension, safepoint polls, stack maps, diagnostics requiring
unique PCs and reloadable code. Reject a group if wrappers could introduce
an untracked root or invalidate a saved return address. A later managed
phase must prove GC maps and exception ranges for every redirected call.
Distinguish source-level leaf functions from target code that calls software
floating-point helpers. Inspect the emitted helper calls. Admit only known
symbols with matching ABI, side effects, exception and floating-point
contracts. Unknown or replaceable helpers remain ineligible.

1. Process leaf bodies first. Assign deterministic block and SSA numbers,
   resolve aliases and compare exact typed operations in control-flow order.
2. Include target, calling convention, integer width, overflow and rounding
   rules, signed zero, NaN payloads, fast-math flags, pointer and record
   layouts, alignment, memory flags, effects, hidden parameters, attributes,
   section constraints, instruction set mode, relocation targets and addends.
   Compare downstream attributes including overflow promises, alias scopes,
   `noalias`, TBAA, unwind and target features. Reject candidates when
   later lowering can attach different assumptions. Resolve local IDs
   to program identities before comparison. Unknown facts block sharing.
3. Bucket canonical encodings by hash and verify complete structural equality
   for every match. Force collisions in tests. Bound comparison work and
   retained IR bytes using deterministic counts, never elapsed time. Sort by
   stable module-relative logical IDs before spending the budget. Avoid
   absolute paths and discovery order. On exhaustion leave remaining
   functions independent.
4. Choose a stable representative. Redirect private direct calls. For public
   entries preserve distinct symbols and addresses with ABI-correct wrappers
   only if profitable and source attribution survives. Otherwise skip.
   Keep the mapping through [LLVM linking](../crates/lumen-codegen/src/llvm/link.rs)
   and verify final symbols after optimization and linking.
5. Reject a transformation that changes linkage, stack bounds, traps, unwind
   behavior or caller-visible identity. Charge wrappers, extra branches,
   veneers and alignment against estimated savings. Recheck final code after
   LLVM inlining, relaxation and dead stripping. If the measured image grows,
   keep the unmerged configuration for that target. Never merge by source
   spelling, size or raw machine bytes alone.

For each shared PC range, report every candidate logical ID and source span.
Attribute samples to the shared body unless an entry or caller disambiguates
them. Keep distinct bodies when crash reporting must recover a unique method.
Verify that exported names, address significance and the map survive linking,
stripping and the final SDK image step. Key cached results by policy version,
features, target contract, dependencies and layout. Never reuse an earlier
map after code or link settings change.

### 4. Pool immutable data and trim metadata

Share identical immutable, address-insensitive constants by exact bytes,
encoding, length, alignment, section, lifetime and relocation identity.
Retain object identity, separate writable storage, per-type statics, GC
roots and initialization guards. Keep literal pools within instruction
reach. Compare target-endian bytes and relocation-bearing records only
after target layout is known. Leave placement to the backend when sharing
costs extra loads.
Preserve embedded zeros, NaN payloads and signed zero. Share string backing
bytes independently of language string interning rules.

Use the same root graph for types, method signatures, lookup tables,
exception strings and generic dictionaries. Intern compatible immutable
payloads while preserving tokens, per-context handles and dispatch identity.
Keep metadata required by reflection, serialization, debugging, exceptions
and reload. Require positive live and negative unused markers. Compare
actual retained records and relocations, not just string searches.

### 5. Research generic sharing separately

Defer implementation until the reference-generic probe compiles, runs and
shows real duplicate bodies. Begin with closed CIL reference instantiations once the exporter can
represent them. Keep one logical method per instantiation. Share a body
only when calling convention, GC layout, constraints, dispatch, type tests,
boxing, static storage and exception behavior agree or are supplied by an
explicit context. Charge dictionary loads and storage to the result.
Keep value types specialized until equivalence is proven. Measure distinct
instantiations separately from bodies eliminated through inlining. Other
languages reuse the same body registry with their own eligibility facts.

### 6. Link, report and roll out

Use additive Cargo features for optional optimizer support and diagnostics.
Keep compiler infrastructure off target. Preserve existing defaults and an
off switch. A proposed compiler policy selects off, report-only or safe
sharing. Report-only must not change the emitted image. Fast initially skips
expensive comparisons. Balanced and Speed require measured cost and runtime
evidence. Size is the first candidate for safe sharing. Keep aggressive ICF
out of shipping presets. Probe actual linker capabilities per SDK and fall
back to ordinary linking when address significance cannot be guaranteed.

Emit a versioned optional sidecar alongside the existing link requirements.
Record input instances, translated methods, roots, live definitions,
specializations, comparison counts, skips by reason, body groups, wrappers,
pooled data, remaining metadata and time per stage. Include stable logical
IDs and symbol mappings for diagnostics. Keep absolute local paths out of
published reports. Use paired builds with identical inputs and settings,
changing one policy at a time. Report signed deltas in text, read-only data,
initialized data, BSS, file size, loaded segment spans, stack and measured
heap peaks. Count final linked savings once. Mark missing measures unknown.
Keep host compiler cost separate from target cost.

## Validation and release gates

| Batch | Evidence required before promotion |
|---|---|
| Loader and reporting | Duplicate buffers released, context isolation intact, malformed input rejected, stable reports, report-only output unchanged. |
| Graph and private folding | Same results with sharing off and on. One proven private body, distinct controls, preserved entry identities and no missing live imports. Test duplicate paths, diamonds, cycles, forced hash collisions and input order permutations that preserve initialization. |
| Language coverage | JS and TS closures with independent captures, live module bindings and distinct function objects. C# delegates, statics and exceptions. Pascal, GDScript, Python, Lua and Luau numeric pairs through the same shared pass. Track unsupported features explicitly. |
| Data and generics | Live and dead metadata controls, independent mutation, GC during calls, distinct generic statics and correct reflection results. A rejection never counts as sharing. |
| Target rollout | Start with host, DS ARM9 and big-endian GameCube. Track each of the [eleven targets](portable-runtime.md#console-matrix) independently. Verify each target's actual SDK link. Report CPU model, emulator and physical hardware results separately. |

### Required negative and target controls

* Keep mutually recursive calls out of the first pass. Force identical hashes
  for unequal relocation addends and different alias or arithmetic flags.
  Check independent counters, address comparisons, mutable arrays, callback
  registration, side effects and exception order. Include one tiny pair
  where an extra branch or veneer costs more than the saving.
* DS and GBA must preserve ARM versus Thumb entry state, the low address bit,
  interworking branches, software float conventions and veneer costs. Check
  signed zero and NaNs without conflating numerical equality with bit equality.
* On GameCube verify big-endian literals and pointer relocations. On MIPS test
  small-data addressing, GP reach and ABI differences including N64 N32.
  On Mega Drive check 68000 alignment and branch reach. Keep the remaining
  targets on their own SDK checks even if they share a CPU family.

### Proposed promotion thresholds

Start with the existing [multi-language movement](../examples/console-gc/game/game.json)
and [C# physics](../examples/console-gc/game/vectors.json) fixtures. These are
integration controls. Before changing defaults, add a pinned real application
workload, such as an Ember gameplay module with its actual host imports.
Record its revision, export manifest, inputs and expected results. If there
is no compatible workload, keep the optimization opt-in.

For each target independently, propose at least 1% smaller aggregate
file-backed allocated sections on representative workloads, no individual
loaded-image growth, no additional peak RAM and no correctness failures for
the Size default. Treat the percentage as a decision threshold, not a forecast.
Keep Fast, Balanced and Speed unchanged pending separate latency budgets.
Use [the CPU harness](../examples/console-gc/check.py) for stack high-water
and peak requested allocation. These omit other resident memory. On hardware
record the link map, overlapping live memory regions, allocator high-water
marks and stack watermarks during the same fixed input trace. Count reserved
arenas once. Missing measurements block a RAM claim.

Use the [workspace validation cadence](../AGENTS.md#batch-implementation-before-validation).
Integrate related changes, review the combined diff and run focused checks
once per batch. Only the coordinator runs heavy validation. Use representative
non-synthetic multi-module programs as well as duplicate-heavy and already
unique controls. Require zero semantic regressions and reproducible evidence
of net savings before changing defaults. If a target grows or regresses,
disable the responsible transformation there and retain the evidence.

Land harness and loader changes independently, then any justified graph,
body sharing and pooling work. Keep generic research independent of rollout.
Give each shared interface
one owner. No phase requires a second runtime, a per-language optimizer or
changes to Ember.
