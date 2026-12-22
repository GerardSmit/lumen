# Type propagation in Let's Settle This

This is a record of one review of type propagation. Its counts and IR excerpts belong to the builds named beside them, not to the current code.

The Studio entry is an ES2020 JavaScript bundle. Its original TypeScript annotations are gone before Lumen reads it. Two inputs to specialization remain available today. The shared IR proves facts from executed operations, and compiled code can check the types of dynamic values before using them. Both approaches also work for the headless simulation.

The clearest case in this review is a counter initialized to a numeric constant and advanced with `++` or `--`. The shared optimizer already proves its type. This change carries that proof into LLVM's numeric loop and function lowering. A coordinate read such as `p.x` needs a different proof, since a plain object can change between reads.

The sections below retain the original findings and later follow-ups. For the hot loops see [integer arithmetic in the scene](#scene-profile-and-32-bit-arithmetic), [bounds and stores](#guarding-the-inner-loop-in-distances) and [lifetime rules](#v16-frame-lifetime-and-zero-stores). The [combined report](README.md) separates experiments from the changes that were measured and retained.

## What the game supplies

Game paths refer to the sibling `letssettlethis` checkout at `ff35fb12`. The project manifest selects `.ember/village.js`. The Studio build in `tools/build.mjs` bundles `src/studio.ts` with esbuild as an IIFE. The separate harness in `tools/lumen-bench.mjs` builds the simulation and optionally the scene with a recording renderer. Its state output is useful for comparisons. It does not exercise the Studio renderer.

These are static token counts in the three existing bundles. They describe the code present, without weighting by execution frequency. They do not measure speed or count distinct objects.

| Token pattern | Studio | Simulation | Scene |
|---|---:|---:|---:|
| Member access ending in `.x` or `?.x` | 483 | 180 | 482 |
| Member access ending in `.y` or `?.y` | 488 | 191 | 484 |
| `===` or `!==` | 1,024 | 450 | 980 |
| Of those, immediately following a `kind` member | 207 | 126 | 193 |
| `++` or `--` | 217 | 112 | 215 |
| Loop endings of the form `; name++)` | 134 | 46 | 132 |
| `new Uint8Array` | 37 | 8 | 34 |
| All `new` expressions naming numbered integer or float arrays | 64 | 14 | 60 |
| Direct `Math.method(` spellings | 693 | 206 | 687 |
| `Number.isInteger(` | 19 | 19 | 19 |
| `**` followed by the token `2` | 16 | 11 | 16 |

I scanned the files with the project's TypeScript 7.0.2 scanner, skipping trivia, rescanning template continuations and regular expressions, and matching token sequences. All three scans finished with balanced braces and no unknown or unterminated token. Member counts include reads, writes and optional chains. Matching text alone inflates some figures because the bundle includes large strings of asset data. For example, a raw search for strict comparisons finds 1,937 matches in Studio.

Four lines in Studio account for **260,139 of 368,114 tokens (70.7%)**. They initialize `sprites` (line 4641), `groundLight` (4644), `undergrowth` (4645) and `shadows_default` (5581). Together they contain 79,335 numeric literals. Compilation cost and whole-module service counts can therefore be dominated by one-time initialization. The simulation omits this rendering data.

| Input relative to the game checkout | Bytes | SHA-256 at inspection |
|---|---:|---|
| `.ember/village.js` | 3,832,969 | `f99f19be589c5cd57fa2d44883a1e4d5aedb2f5237c4af0101e480f8861c73d4` |
| `.ember/perf/village.js` | 161,683 | `7c7dceff6c1d7c959a3e7f1632fe2f8352a6552e913b839d0e30f7776b23503d` |
| `.ember/perf/scene.js` | 3,813,443 | `cedf646d9307beae5505feebb0d0d136438ee7fb357af8e49b5e0aa3527a60b7` |

## Where types survive

1. For a direct `.ts` input, [the module walker](../../crates/lumen-aot/src/walk.rs) preserves byte positions while stripping type syntax. Its `bundle_visiting` callback also supplies the original TypeScript as an optional final argument. The [LLVM CLI adapter](../../crates/lumen-cli/src/llvm/dynamic.rs) discards that argument and passes path plus stripped source to `compile_dynamic`. The esbuild bundle has no such original argument.
2. The [JS frontend](../../crates/lumen-js/src/ir/mod.rs) builds a module with an empty layout list. It chooses `Number::Double` as the usual arithmetic kind. That is a prediction, and a JavaScript number in the managed program can also have an integer representation. The optional [TypeScript checker](../../crates/lumen-js/src/typescript/check.rs) projects structural objects to `TKind::Object`. It grants a class index only to a qualifying nominal instance. Even loading a type table would leave the layout of a structural `Point` unspecified.
3. [Shared inference](../../crates/lumen-vm/src/ir/infer.rs) tracks constants, arithmetic, type tests, genuine class layouts and calls whose targets it can establish. Joins keep facts that hold on every incoming path. An escaping closure loses the benefit of a closed set of callers. A field without a known layout generally has type `Any`. Budgets and repeated changes can also cause inference to fall back to local analysis.
4. [Program lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/program.rs) prepares and fits the IR, then computes types for those final register and instruction numbers. [The general body](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) consumes these facts for tags, stores and fixed slots. The [typed loop body](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs) may guard arithmetic operands, keep values in machine registers and resume the general compiled body at the same instruction. [Numeric twins](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) are separate, effect-free function bodies that can retry the call through the general compiled body.

## What the emitted LLVM shows

I inspected two outputs from the JavaScript LLVM compiler at `16c2687e`, with `--llvm-opt none`. These files under `target/lst-llvm/head/` show the initial lowering after Lumen IR preparation. They predate both this change and separate local edits in the JavaScript frontend. Use a matched workspace comparison for attribution.

| File | Bytes | Program bodies | All definitions | Calls to `lumen_d1_*` | Conditional branches |
|---|---:|---:|---:|---:|---:|
| `village.none.ll` (simulation) | 120,885,810 | 599 | 614 | 50,861 | 195,086 |
| `probe.none.ll` ([source](probe.js)) | 964,084 | 16 | 23 | 440 | 1,575 |

The [static inspector](inspect_ir.py) counts call instructions inside definitions. I also decoded the names from the [embedded program image](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/image.rs), using the body ID `135266304 + function ordinal`. The open entry registers `tileIndex` as ordinal 165, `relief` as 170, `unprojectGround` as 200 and the probe's `sum` as 13. Neither module has a numeric twin definition in the range starting at 138412032. A single program body can still contain a typed loop path.

| Function | ID after `lumen_local_` | `br i1` | All `d1` calls | `get_field` | `arith` | `increment` | `phi double` |
|---|---:|---:|---:|---:|---:|---:|---:|
| Simulation `project` | 135266439 | 119 | 28 | 6 | 5 | 0 | 0 |
| Simulation `tileIndex` | 135266469 | 41 | 8 | 2 | 2 | 0 | 0 |
| Simulation `inside` | 135266470 | 171 | 46 | 2 | 0 | 0 | 0 |
| Simulation `relief` | 135266474 | 839 | 182 | 10 | 11 | 6 | 0 |
| Simulation `unprojectGround` | 135266504 | 563 | 130 | 12 | 15 | 2 | 6 |
| Probe `sum` | 135266317 | 36 | 7 | 0 | 0 | 2 | 2 |
| Probe `update` | 135266318 | 39 | 10 | 0 | 2 | 2 | 0 |
| Probe `points` | 135266319 | 121 | 30 | 6 | 2 | 0 | 0 |

Three details guide the optimizations.

- In `tileIndex`, the `get_field` calls at lines 529793 and 530176 refer to pool entries 342 (`y`) and 340 (`x`). A captured-cell read and multiplication intervene. The IR contains both an arithmetic service and two `fmul double` instructions for the product, with the analogous pattern for the sum. This is evidence of existing numeric fast paths plus fallback code. A known shape alone cannot prove the captured value of `SIZE`.
- In `sum`, lines 23532–23533 already have two double phi nodes. The later path computes the accumulated sum with `fadd` at line 24038, subtracts zero at 24045, writes the result at 24057, and has both `lumen_d1_increment` at 24109 and `fadd` at 24125 followed by a double store. This is a concrete place to retain the counter in a register. The frontend's separate change to omit the subtraction when the old value is unused must be accounted for independently.
- In `classify`, four comparison services correspond to checks against undefined and null at lines 22132, 22315, 22498 and 22681. In `points`, six guarded field reads, a field write and two strict comparisons remain. This is an important counterexample to replacing every two-coordinate object with a pair of numbers. The probe observes mutation through an alias and tests identity.

The simulation contains 275 static increment service sites across the module. The two loops in `relief` alone contain six such sites because lowering can duplicate paths and the optimizer can turn ordinary subtraction into an increment. Neither the number of source update tokens nor the number of service sites is a runtime call count.

## Change in this review

[The JS update operator](../../crates/lumen-js/src/ir/expr.rs) emits `Op::Increment` directly. Separately, [the shared optimizer](../../crates/lumen-vm/src/ir/opt.rs) rewrites a matching addition or subtraction by a small whole constant into the same operation. Previously the LLVM analysis decoded this as a generic effect. That erased the counter's numeric kind at the loop edge and prevented otherwise eligible functions from getting a numeric twin. The general body already had an inline increment with several tag and overflow paths.

`Analysis::decode` now reads the existing `infer::Types` fact **before** the increment. For a proved `Num`, `Int` or `Int32` it builds the corresponding constant and reuses the existing addition operation. Both numeric paths consume that same description. There is no new runtime service, target dependency, type checker dependency, or change to the original operation used on fallback.

| Input at this instruction | Lowering behavior |
|---|---|
| `Num` | Add the signed step as an exactly representable double. |
| `Int` | Use the checked 64-bit addition path. On overflow, the existing service handles wrapping, promotion or an exception under the active rules. |
| `Int32` | Use 32-bit addition with the existing checked or wrapping policy. |
| Unknown, text, boolean, single precision, class or other value | Preserve the general increment. Converting a string before increment differs from concatenation. Widening a single-precision input also changes rounding. |

The regression `increment_keeps_numeric_loop_counters_in_registers` starts with subtraction in a real loop, requires the shared rewrite to increment, lowers a numeric twin, verifies the SSA graph and checks returned bits with the code generator's reference evaluator. It includes a fractional start, signed results at both integer widths and checked underflow. `increment_keeps_coercion_and_single_precision_in_the_general_body` covers the exclusions. The evaluator is a unit-test oracle. Only separately compiled and linked program runs can establish standalone execution.

## Second review of the isolated compiler

The comparison below uses the **workspace baseline** in `target/lst-llvm/before/` and the **isolated candidate** in `target/lst-llvm/isolated/`. Both inputs are the simulation bundle at `--llvm-opt none`. The workspace baseline already contains changes relative to `16c2687e`. The candidate combines the increment work with other changes to inference, tag checks, constant loads, rule handling and service calls. The deltas measure that batch. The live checkout has since changed again.

| Static measure in `village.none.ll` | Workspace baseline | Isolated candidate | Change |
|---|---:|---:|---:|
| LLVM bytes | 118,523,380 | 98,167,383 | −17.2% |
| Program bodies | 599 | 599 | 0 |
| Conditional branches | 191,699 | 150,919 | −21.3% |
| `lumen_d1_*` calls | 49,747 | 47,155 | −5.2% |
| `load` service | 6,956 | 5,727 | −1,229 |
| `test` service | 2,252 | 1,274 | −978 |
| `clear` service | 18,922 | 18,634 | −288 |
| `increment` service | 274 | 200 | −74 |
| `compare` service | 1,079 | 1,051 | −28 |
| `get_field` service | 3,574 | 3,580 | +6 |
| `arith` service | 1,036 | 1,036 | 0 |

The service counts come from the matching `.none.json` reports. Here `load` refers only to the runtime service that materializes a constant. The isolated simulation also has 298,329 ordinary LLVM `load` instructions. The baseline report lacks the module-wide SSA instruction counts, so I examined the definitions below directly in both LLVM files.

### Effects inside the same functions

Each cell gives the baseline followed by the isolated candidate. Body IDs are from the simulation. The table counts every fallback, side exit and resume block in the indicated definition.

| Function and body ID | `br i1` | `d1` calls | `increment` calls | `phi double` | `store double` |
|---|---:|---:|---:|---:|---:|
| `tileIndex` 135266469 | 41 → 39 | 8 → 8 | 0 → 0 | 0 → 0 | 4 → 4 |
| `relief` 135266474 | 762 → 630 | 157 → 151 | 6 → 4 | 0 → 1 | 61 → 59 |
| `generateWorld` 135266492 | 4,298 → 3,344 | 1,213 → 1,157 | 14 → 8 | 0 → 5 | 246 → 235 |
| `populate` 135266498 | 3,837 → 2,991 | 969 → 894 | 18 → 9 | 5 → 9 | 236 → 228 |
| `unprojectGround` 135266504 | 530 → 409 | 119 → 115 | 2 → 1 | 6 → 7 | 73 → 70 |
| `shortestPath` 135266550 | 1,875 → 1,539 | 402 → 375 | 10 → 5 | 8 → 11 | 110 → 115 |

Across the 599 matched bodies, 43 lose at least one increment service site and 238 lose at least one truth-test site. Neither service gains sites in any body. The six additional field calls occur in five functions, including two in `advanceUnits` and one in `observe`. All five also lose increment sites. Inspect duplicated field paths when expanding typed loops. In particular, `shortestPath` gains five double stores and six clear sites. A lower branch count alone cannot establish that the generated loop spends less time moving values between registers and the activation.

### A successful length cache lookup leaves the typed loop

The following instructions in `isolated/village.none.ll` belong to `relief`. The line numbers refer to the unoptimized candidate file.

1. Line 420543 defines `%2353 = phi double` with a zero start, a resumed value and the back edge from block 7371. Line 427846 computes the back-edge value with `fadd double %7364, 1.000000e+00`.
2. Lines 420675–420681 subtract one from the cached count, write tag 4 (`INT`) to byte offset 64 of the activation and write the resulting integer to offset 72. [The cached length emitter](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) reads the count as unsigned 32-bit and excludes zero.
3. Lines 420706–420711 reload offset 64 and require tag 5 (`NUM`). On the cache-hit edge just described this must fail. Lines 420714–420720 spill `%2353` into slot 3 and return to general block 680. The double comparison at line 420725 is reachable via other paths that produce a double bound.

This is a concrete missed optimization even though the loop now has an SSA counter. The hit count in an actual game run remains unknown. **A cached count minus one fits exactly in a double.** Keep that fact on the cache-hit edge until comparison, or guard the general mixed comparison as described below. An ordinary field or getter named `length` can still supply an arbitrary value. Keep the original tagged value available to other consumers and resume after any already-completed read so a getter runs only once.

### Independent observations in Studio

The isolated Studio module alone contains 272,732,965 bytes, 932 program bodies, 372,008 conditional branches, 339 double phi instructions and 238,896 service calls. There is no matched Studio baseline in this comparison. Its `relief` (135266434), `generateWorld` (135266452) and world `populate` (135266458) match all five candidate columns above. Studio also has a different function named `populate` at 135266986. Use the body ID and source context to identify these functions.

The large anonymous body 135266392 at line 228102 accounts for 136,734 service calls (57.2% of the module), including 114,675 of 124,006 constant loads (92.5%) and 6,049 of 7,191 creations. It contains only one of the 387 increment calls. Focus initialization work on this body. Evaluate loop improvements in the smaller bodies separately. In both isolated bundles `tileIndex` still has two field calls, two arithmetic calls and four double stores. Carrying numeric field values into their consumers remains a separate opportunity.

### Correctness findings

The validation owner reported that both `increment_` regressions passed on the live tree. The archived simulation runs in **both** `before/village.err` and `isolated/village.err` stopped at `No route to destination` with status 1. They provide no end-to-end equivalence or timing result. The archived `path.js` diagnostic with `isolated/path.out` shows that retrieving the destination with literal 55 succeeds, searching via a map fails, and testing the numeric destination directly finds the path.

The validation owner isolated the failure to mixed numeric keys. An [integer typed-array read](../../crates/lumen-vm/src/managed/dynamic/typed.rs) uses `library::int_out`, which returns `INT` under the first isolated JS rules. A JS numeric literal can have tag `NUM`. [Key normalization](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) and [key equality and hashing](../../crates/lumen-vm/src/managed/dynamic/arith.rs) use `NUMERIC_KEYS_UNIFY` to reconcile them. Enabling this rule in the JS frontend fixed pathfinding. The validation owner confirmed that **both states in `keyed/village.out` matched Node exactly**. This run predates the mixed-comparison change below. Further regression cases should cover maps and sets in both insertion orders, rehash and deletion, signed zero, NaN and numbers distinct from booleans or BigInts.

### Follow-up fix for chained hooks

The isolated snapshot protects `Op::Length` from arbitrary hook results but still infers `Text` unconditionally for `Op::Concat` (`ir/infer.rs` lines 978–985). In `managed/dynamic/arith.rs` lines 1029–1043, `concat_all` can return the result of `Hook::Concat` unchanged. A hook returning an object can therefore cause a later length operation to take the “known text” inference case, even if `Hook::Len` returns a reference. A falsely inferred scalar may suppress a retain or release. [Luau registers both hooks](../../crates/lumen-luau/src/ir/mod.rs). This risk comes from source review and has no demonstrated involvement in the simulation failure.

The later [shared inference change](../../crates/lumen-vm/src/ir/infer.rs) preserves the text result for an empty join, proved scalar parts and multi-part joins when the module has no concatenation hook. It leaves the result unknown when a hook could supply it. A single object passes through `concat_all` unchanged even without a hook, so a single part also needs a scalar proof. `Op::Format` keeps its own text rule. These changes postdate the isolated measurements above.

The [regressions](../../crates/lumen-vm/src/ir/tests.rs) `concat_hooks_and_single_objects_can_feed_length_hooks` and `concat_infers_text_when_no_object_can_supply_the_result` cover ten input combinations. They reuse an operand as the destination, apply length in place, copy the result and overwrite the original. They check the inferred types and whether the length and copy instructions can leave references. Execution of these new cases belongs to the consolidated validation run.

## Review of the second candidate's mixed comparisons

This section covers source review of the later candidate. The earlier LLVM counts and the numeric-key run cannot establish its performance or correctness. I examined the [typed body](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs), [SSA number handling](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs), [range check](../../crates/lumen-vm/src/bytecode/jit/emit.rs), [LLVM comparison predicates](../../crates/lumen-llvm/src/lower/math.rs) and [runtime numeric ordering](../../crates/lumen-vm/src/managed/dynamic/arith.rs).

| Case at the comparison | Candidate behavior |
|---|---|
| One known double and one unknown slot, in either order | `Policy::pair` requests a temporary double for the unknown operand. Both a branch (`IfCmp`) and a stored result (`Cmp`) use this rule. |
| Unknown slot holds `NUM` | Select the original payload by bitcast. Signed zero, NaN and infinities retain their bits. Only inequality is true on unordered operands. |
| Unknown slot holds `INT32` | Truncate to the low word and sign-extend before converting. An unsigned low word of `0xffffffff` represents −1. |
| Unknown slot holds `INT` | Accept the inclusive interval from −2^53 through +2^53. The general comparison handles larger integers, including those that happen to be exactly representable. |
| Other tag, including boolean, reference or single precision | Resume general comparison with the original payload, preserving language conversions and hook behavior. |
| Both operands have known, different integer and double kinds | The existing comparability test still sends these pairs to general lowering. The new path addresses the dynamic bound in the earlier `relief` example. |

`Policy::apply` leaves a widened input out of the persistent register map. `Lower::native` defines a local SSA variable keyed by register and machine type. This lets `Numbers::compare` read the converted value without writing the activation. Subsequent code that needs the unknown source must load its original word. If the result aliases that operand, the normal destination write replaces it with a Boolean. A comparison without a result destination leaves the word untouched.

The guard has a valid failure path because the request to read the operand is nonempty. `Typed::flow` marks the instruction for fallback, and the typed body captures its entering machine values before fetching operands. A failed guard writes those values back and resumes the same operation. The temporary is absent from that snapshot. Once an earlier effect in the same instruction has committed, the policy declines a comparison that would require a speculative read. Arithmetic still uses its existing widening policy.

The two `mixed_comparison_` regressions cover operand order, commitment, register facts and the conversion helper's range, low-word and floating-point cases. A useful integration test would branch with `IfCmp`, then read the original integer on both successors. Include an out-of-range integer and a getter with a counter to detect an incorrect restart. Repeat with the result written over each operand. These exercise the joins, reference handling and general-body transition beyond the helper tests.

**Loop-entry guards need the destination's type facts.** An indexed read can use a double in slot 1 as its key and replace slot 1 with an integer. A subsequent loop may promote slot 1 as a double based on its back edge. Consulting the indexed read's pre-instruction proof would validate the old key and could reinterpret the integer bits as a double. I flagged this separate risk during review. The later working-tree source uses the target instruction for promotion and general-body re-entry, restoring the predecessor location after fetching promoted slots. A regression should use an aliased key and destination, then multiply by a double in the loop. This observation is based on source inspection.

## Second candidate results and remaining comparison work

The validation owner reported that the **v2 simulation and stress probe matched Node**. This section uses the artifacts under `target/lst-llvm/v2/`. The initial `probe` and other bundles are outside this result. The v2 simulation has 599 program bodies at `--llvm-opt none`. Its LLVM contains 97,218,412 bytes, 145,779 conditional branches and 46,372 calls to runtime services. It has 1,051 static `compare` call sites at both `none` and `speed`. A fallback retained in LLVM can execute very often or hardly at all.

The original mixed-tag exit in `relief` is addressed. In `v2/village.none.ll`, lines 415303–415309 write the cached length as an integer, lines 415338–415355 accept that tag if its payload is in the exact range, and lines 415367–415371 convert the integer and compare it to `%2316`. A successful cached count is in range by construction. The general fallback remains reachable for other bounds. The measured result here is the emitted control flow. These counts cannot establish a frame-time change.

### What the simulation actually called

The [service counter generator](profile_services.py) produced `village-counters/counters.c`. Its comparison wrapper at lines 141–146 records the two operand tags **before** calling the underlying service. In `village-counters/counts.json`, comparisons account for 8,950,029 of 66,208,423 counted calls (13.52%). The table lists operand pairs in left-to-right order.

| Tags | Calls | Share of comparison calls | Candidate action |
|---|---:|---:|---|
| `INT / NUM` | 6,403,437 | 71.55% | Share exact widening with general comparison lowering |
| `NUM / INT` | 11,710 | 0.13% | Handle the opposite order without reversing the predicate |
| `NIL / SHORT` and `NIL / TEXT` | 693,595 + 525,360 | 13.62% | Resolve empty-versus-text equality from tags |
| `TEXT / SHORT` and `SHORT / TEXT` | 561,153 + 332,443 | 9.98% | Resolve equality from distinct representations |
| `TEXT / TEXT` | 267,518 | 2.99% | Accept an identical payload, otherwise compare content |
| `SHORT / SHORT` | 140,871 | 1.57% | Compare packed bits |

These are opportunity counts. The separate `mixed_ops` histogram groups both orders of the integer/double pair together by opcode. The wrapper does not cross-tabulate that pair against instruction, caller, known compiler type or integer magnitude. In particular, the text and empty shortcuts below apply to equality operations only. The profile also reports 10,048,268 integer results from indexed reads. This is consistent with the access patterns below. The counters do not connect specific reads to specific comparisons.

### Where to change numeric comparisons

The simulation bundle computes `closed = open instanceof Uint8Array ? 0 : -1`. Both arms produce JS doubles, while the integer arrays supply integer words. Three concrete examples in `v2/village.none.ll` show why the existing typed comparison improvement alone misses work.

| Function | Bundle lines | LLVM lines | Observation |
|---|---:|---:|---|
| `distances` | 1426–1435 | 742653–742689 | Slot 17 holds `open[next]`. Only tag 5 reaches the inline comparison with slot 6. |
| `shortestPath` | 1484, 1511, 1519 | 791528–791558 | The same pattern uses slots 28 and 6. An integer read reaches strict equality service opcode 7. |
| `clearCorner` | 1449–1451 | 753342–753390 | Both tags are dynamic. Matching doubles or matching integers go inline. A mixed pair reaches opcode 7. |

These checks survive LLVM optimization. In `v2/village.speed.ll`, body 135266550 (`shortestPath`) still tests slot 28 for tag 5 before calls `%6541`, `%7468`, `%7825` and `%10085`. Body 135266542 (`distances`) does the same for slot 17 before calls `%2124` and `%3169`. The identifiers describe the generated files, with no claim about how often any individual site ran.

First, in [`Lower::compare_scalars`](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs), replace the same-tag check when exactly one side is a known double with the existing guarded conversion from `widen_number`. Share the emitter with the typed body. Pass a local miss block that leads to the existing comparison service. Use the existing result block and `store_flag` for destination ownership. Leave the opposite operand in its original slot, preserve the order of relational operands and handle an aliased result only after reading both words. Primitive numeric equality also covers strict equality under the shared runtime rules. Keep identity comparison separate. Preserve NaN, signed zero, infinities, exact endpoints, the adjacent unrepresentable integers, negative 32-bit payloads, and fallbacks for Boolean coercion, BigInt, boxed values and hooks.

Second, save work at the producer. A checked integer view of at most 32 bits already proves an exact conversion. Pass that fact and SSA value directly to a comparison when the read succeeds. A cached count has the same useful range proof. An integer compared with a proved, exactly representable integral double constant can instead use integer comparison against the equivalent integer. This also handles integer operands outside the exact double range. The conditional `closed` value requires a fact valid for **both** arms. Only fold a known literal, or retain an integral range fact at the join. Keep an observable read, bounds failure, detach check or getter in its original position. Avoid converting every JS integer in the runtime just to accelerate comparisons.

Third, distinguish the numeric values already in SSA from the numeric types proved for activation slots. In v2, `Policy::native` declines equality if both operands are absent from its register map. When [shared inference](../../crates/lumen-vm/src/ir/infer.rs) proves one such slot has type `Num`, the policy could fetch it as a double and request temporary widening for the other. The first can stay in SSA while its type holds. The second keeps its original tagged representation. Use the same input facts in the control-flow analysis and lowering so that they agree about possible fallback edges.

### Where to change text comparisons

In `walkable` (bundle line 776), the literals `bridge` and `stump` trigger a `SHORT` guard at LLVM lines 409689 and 409874. The longer `mountain` literal at 410030 still gets two impossible numeric checks at 410078–410098. These survive at `speed` in blocks 283 and 289 of body 135266472. In `grid` (bundle line 1769), the same `sapling` constant, pool index 1133, gets a short-string guard at 976602 and two numeric tests at 1014421–1014441. The typed body clears local tag facts at instruction boundaries. [Shared inference](../../crates/lumen-vm/src/ir/infer.rs) can still prove `Type::Text` without identifying the physical representation.

Use that proof to select text equality **instead of emitting numeric dispatch**. For a known `SHORT` and either `Eq`, `Ne` or `Strict`, handle an empty tag, `SHORT` or `TEXT` with one guard. Equality on that path is `other_tag == SHORT && other_bits == short_bits`. Invert only for `Ne`. The [runtime text comparator](../../crates/lumen-vm/src/managed/dynamic/arith.rs) uses exactly this representation distinction. A packed word contains its length and mode as well as the bytes. Its auxiliary name hint is irrelevant.

When only the semantic text type is known, inspect the actual tags. A text and an empty value always compare unequal. Two ordinary `TEXT` words with the same payload compare equal. Distinct buffers may have identical content. Keep byte comparison for those and retain the service for uncertain representations such as `REF`, which can hold text or an object. Preserve symbol handling, loose conversion of numeric strings, relational text order, and hook calls. Never infer inequality from distinct constant indices or from different addresses alone.

For optional chaining, an empty predecessor already establishes the result of a strict comparison against a text literal. A control-flow simplification can route that edge past the comparison when the other operand is effect-free, preserving every required release and any live result. The [current forward folder](../../crates/lumen-vm/src/ir/opt.rs) clears local constants at block leaders. Carrying the edge fact into the comparison would remove repeated work after the join.

### Keep uncommon code small

For cold functions and unresolved pairs, [`lumen_d1_compare`](../../crates/lumen-vm/src/managed/dynamic/arith.rs) currently clones both operands with `Regs::get`. A shared, non-reentrant primitive comparison helper can borrow them with [`Regs::peek`](../../crates/lumen-vm/src/managed/dynamic.rs), reusing `num_cmp`, empty semantics and `text_bytes_equal`. Return an optional Boolean. End both borrows before modifying the destination or entering a hook, conversion or general service that might move the activation. Keep the existing cloned path for those cases. This option reduces reference-count traffic without expanding every caller.

For a follow-up measurement, break down comparisons by opcode and pair, count how many integer operands exceed the exact range, and distinguish candidates with one known double from two unknowns in the compiler report. Compare the same state outputs, text/number stress cases, service counts and object size. Time the uninstrumented binary separately.

## Scene profile and 32-bit arithmetic

The scene exercises rendering work omitted from the simulation. The following counts are from the existing `target/lst-llvm/v2/scene-counters/{counts,sites}.json` files. They cover one instrumented scene run with 494,726,488 counted runtime calls. They measure frequency only. The live checkout contains additional compiler work and the profile predates those changes.

| Scene observation | Calls | Evidence |
|---|---:|---|
| All arithmetic services | 121,326,854 | `service.arith` |
| Ground noise `hash` | 98,012,649 | Seven arithmetic sites in body 135266864, each hit 14,001,807 times |
| Ground noise `noise` | 13,555,852 | Four arithmetic sites in body 135266865, each hit 3,388,963 times |
| All called-field lookups | 110,967,372 | `service.get_called` |
| Lookups named `imul` | 56,140,880 | `method.imul`, recorded before dispatch |
| Called-field lookups in `hash` | 56,007,228 | Four sites, each hit 14,001,807 times |
| All native call services | 111,119,724 | Shared call helpers aggregate many different callees |

Two functions account for **91.96% of scene arithmetic service calls**. The four lookups inside `hash` account for 99.76% of calls to the lookup service for the name `imul`. The counters identify a spelling and a lookup site. They cannot establish that the property still contains the original callable or attribute a shared helper's total to that callable.

### Source and emitted operations

The game defines both functions in `src/rendering/ground-noise.ts` lines 1–16. In `.ember/perf/scene.js` lines 5457–5469, `hash` combines the input seed and coordinates through four XORs, three unsigned right shifts and four calls to `Math.imul`. The last shift has count zero. The caller uses `| 0` four times to reinterpret the unsigned results as signed 32-bit values.

* The [JS expression emitter](../../crates/lumen-js/src/ir/expr.rs) maps these operators to `Op::Binary`. The [IR operator definitions](../../crates/lumen-vm/src/ir/op.rs) make `Arith::number()` decline bitwise operations. In the measured v2 snapshot this leads to the general [`Lower::arith`](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) service path. The function has no loop and includes observable property reads and calls. Optimizing only the typed loop or the effect-free numeric twin cannot cover this body.
* In `v2/scene.none.ll`, body 135266864 has four calls with immediate 9 (`Xor`) at lines 3027075, 3027607, 3027885 and 3028401. Three have immediate 268 (`CONSTANT | UShr`) at 3027878, 3028394 and 3028682. All seven survive in `scene.speed.ll`. The adjacent `noise` body contains four calls with immediate 264 (`CONSTANT | Or`) at 3031209, 3031796, 3032896 and 3033546. These are consistent with the four equally frequent arithmetic sites in the profile. The profile lacks an arithmetic opcode histogram.
* [The JS library](../../crates/lumen-js/src/ir/library.rs) registers `imul` as `Const::Native(Intrinsic::MultiplyInt32)`. The emitted code still resolves the property. At LLVM lines 3026999, 3027534, 3028093 and 3028609 it calls helper 137363522 with `c = 514`, meaning `RECEIVER | 2` for one wanted result. [The direct helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) routes native callees through [`call_any`](../../crates/lumen-vm/src/managed/dynamic/call.rs). [The bit library](../../crates/lumen-vm/src/managed/dynamic/library/bits.rs) calls [`ecma_math::imul`](../../crates/lumen-common/src/ecma_math.rs) and returns **`Word::int32`**, even though JS source calls all these values numbers.

### How v2 selected a bitwise operation

The v2 snapshot dispatched [`Context::arith` and `Context::bitwise`](../../crates/lumen-vm/src/managed/dynamic/arith.rs) in this order. The table covers ordinary numeric inputs. The [JS rules](../../crates/lumen-js/src/ir/mod.rs) enable `COERCES_TO_NUMBER` and omit `UNSIGNED_BITS`, `CHECKED_INTEGERS` and `MATH_DOMAIN_ERRORS`. Other frontends and individual instructions may differ.

| First matching condition | Runtime result and required handling |
|---|---|
| `UNSIGNED_BITS` | Convert both numeric operands through double to wrapping 32-bit words. Return the unsigned word as `NUM` for every operation. Signed right shift still uses arithmetic shift internally. |
| Both operands are `INT32` | Perform the narrow operation and retain the signed `INT32` result. The managed word stores its sign-extended payload. |
| Both operands are integers, including `INT` with `INT32` | Follow the 64-bit path. Preserve reversal or exceptions for negative counts, counts of 64 or more, and overflow or promotion on left shift. |
| Remaining numeric pairs under `COERCES_TO_NUMBER` | Convert through double, truncate modulo 2^32, and return a `NUM`. Only `UShr` uses unsigned conversion back to double. This covers the important `INT32` from multiplication paired with a double shift count. |
| Other cases | Keep the existing service for exact-integer requirements, language conversions, overloaded operators and errors. |

The narrow implementation checks for a negative converted right operand under either `CHECKED_INTEGERS` or `MATH_DOMAIN_ERRORS` **before** choosing the opcode, including AND, OR and XOR. Guard or decline these cases before changing the destination. For a wide left shift, `PROMOTE_INTEGERS` can produce a managed BigInt. Preserve the old operands, constant flag and `IN_PLACE` behavior on every failed guard. Exclude booleans, text, nullish inputs, BigInts, objects, sets, maps and buffers until their distinct behavior is proved. In particular `BOOL_IS_INT` can produce a Boolean result.

The first general-body specialization accepted `NUM` and `INT32` in either order with at least one `NUM` under the coercing rule. It sent two integer words through the existing service. Source and destination may alias. Read both operands and resolve all failure paths before overwriting either. Use the existing destination-release logic or send a counted destination to the original service. Keep the actual input kinds even when the result type is known. The original live [`bitwise_type`](../../crates/lumen-vm/src/ir/infer.rs) and [`Numbers::bitwise`](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) initially assume homogeneous operands. Relaxing inference alone would feed a 32-bit integer to a conversion expecting a double.

One separate v2 language-compatibility check is `Math.imul(-1, 1) >>> Math.imul(0, 1)`. The v2 two-`INT32` branch implies signed −1, whereas JS unsigned right shift yields 4,294,967,295. That prediction motivated the fourth candidate below. The game's final `>>> 0` has a double right operand and uses the coercing branch.

### Reuse existing conversions and machine operations

1. [`trunc_i32_wrapping`](../../crates/lumen-common/src/float/truncate.rs) is the numerical reference. It truncates toward zero and keeps the low 32 bits. Both signs of zero, NaN and infinities become zero. Large finite values may retain low bits even beyond 2^63. Use the same conversion for constants. The final multiplier 2,221,713,035 exceeds signed 32-bit maximum. Saturating it changes the terrain.
2. The live [`emit::wrapping_i32`](../../crates/lumen-vm/src/bytecode/jit/emit.rs) and `emit::bits_op` factor out the [JIT integer path](../../crates/lumen-vm/src/bytecode/jit/translate.rs). The v2 snapshot already has `ConvOp::ToInt32Modulo` and its [LLVM lowering](../../crates/lumen-llvm/src/lower/math.rs). The live helper first recovers exact [signed or unsigned I32 round trips](../../crates/lumen-codegen/src/ir.rs). It uses signed I64 conversion only below magnitude 2^63 and the full operation otherwise. An unchecked out-of-range LLVM `fptosi` can produce poison.
3. Use an existing `INT32` word directly. For a wide integer on a coercing path, the runtime converts to double first. Beyond the exact range this can change low bits. Preserve that conversion or fall back. Keep the low word in SSA where no observer needs the original tagged value.
4. Reuse `Bxor`, `Bor`, `Band`, `Ishl`, `Sshr` and `Ushr`. LLVM lowering masks the shift count by the machine width minus one, so an I32 operation masks by 31. `>>> 0` must still produce an unsigned double on the JS coercing path, and `| 0` must produce a signed one. Neither is a general identity operation. Converting the integer zero back yields positive zero.

### Guard the resolved multiply, then optimize lookup separately

The inexpensive call case requires exactly two fixed numeric arguments and one result. Require tag `NATIVE` and a full 64-bit payload equal to the registered `MultiplyInt32` identifier. A bound native or `NATIVE_METHOD` must miss. The call's `RECEIVER` flag is allowed for this ordinary native. With no native method bit, the actual arguments are at `a + 1` and `a + 2`. Convert each exactly as above, use wrapping I32 `Imul`, and write a sign-extended `INT32` word to the callee slot. Retain the current call path for open arguments, result packs, field-role holes, coercions and possible exceptions. Preserve argument order, getters, reassignment, receiver semantics, cleanup and call-state bookkeeping. Select the function before evaluating arguments and use that resolved callable even if an argument replaces the property.

A compact alternative inside [`quick_intrinsic`](../../crates/lumen-vm/src/managed/dynamic/library.rs) is to read only primitive numeric arguments with `Regs::peek`, reuse the numerical helper and return the same word. End borrows before any mutation or fallback. This can avoid allocating an argument vector where generated code still calls the runtime. It leaves lookup cost in place.

For lookup in v2, [image generation](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/image.rs) flattens the namespace into paths such as `Math\0imul`. [Image installation](../../crates/lumen-vm/src/managed/dynamic/image.rs) creates a map and fresh leaf keys. [Shape growth](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) requires a verified module name hint. An early dictionary entry prevents further shape growth. [`GetCalled`](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) also discards the own-field slot returned by `t_read_site`. Consider canonical module leaf constants or existing shaped initialization for eligible entire namespaces. Cache only the readable slot of a validated shape, reload the current word and guard the exact callee. Replacement in the same slot must take effect. Deletion, getters, changed prototypes and hostile receivers must follow the original lookup rules.

Regression cases should combine count values −1, 0, 31, 32, 63 and 64 with signed extremes, fractional inputs, −0, NaN, infinities, values near 2^32, 2^53 and 2^63, and an unsigned result consumed by a signed operation. Include an overwritten or shadowed `Math.imul`, an alias, a getter, a throwing coercion, a receiver-bound method, and adjacent instruction-level rule changes. Compare arithmetic and lookup counts separately and require equal scene output before timing uninstrumented builds. This review used existing files only.

## Canonical text indices in the third stress probe

The [stress probe](make-probe.mjs) reads an array through a parameter that alternates among numbers, text and values from an `Int32Array`. In line 7 of the v2 output, `words["1"]` appeared as `null` in the serialized result. Node returned the same object as `words[1]`, with `value` equal to 23. A missing property evaluates to undefined and serializes as null inside an array. This was the only reported output difference between `target/lst-llvm/stress3.out` and `v2/stress3.out`.

The fast element paths accept tagged numbers. The fallback in [managed table access](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) also checked for a numeric tag and then looked for the text in the hash table. The element already lived in positional storage. Normalizing all keys to numbers would break `new Map([[1, a], ["1", b]])` and allow guessed indices to bypass ordinary properties.

The third candidate changes the shared runtime at the point where it selects a list position. The [existing cursor parser](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) now serves both enumeration and indexed access. The eligibility test requires a zero-based list with `TEXT_KEYS`, `FIELDS_ARE_KEYS` and no `TRUNCATED_POSITIONS`. There is no dependency on a program name, source expression or frontend identity.

| Input on an eligible list | Behavior |
|---|---|
| `"0"`, `"1"` through `"4294967294"` in canonical decimal | Read, replace or remove the same element as the exact numeric index. Use existing bounds, sparse growth, holes and length handling. |
| Numeric `-0` and `+0` | Both denote position zero. |
| `"01"`, `"-0"`, `"+1"`, `"1e0"`, whitespace or fractional spelling | Ordinary properties, never aliases of positions zero or one. |
| Numbers outside the index domain, including `-1` and 4,294,967,295 | Use the existing property spelling, so numeric and textual forms address the same named property. |
| Symbol whose description is a digit | Retain its identity. |

Short strings are inspected in their inline representation. The counted-text path rejects symbols and overly long candidates before flattening and propagates allocation failure. Existing named accessors remain reachable on text lookup. Text keys retain their original spelling for hooks and inherited fields. After a numeric miss on a list with a prototype, inherited lookup uses the property spelling. The generic `int_key` helper remains unchanged for buffers, strings, tuples and other numeric indexing policies. Maps keep text and numeric keys separate. The existing limit on a single sparse extension still applies, so the boundary case exercises classification without allocating billions of elements.

Three managed regression tests with the `list_index_spellings_` prefix cover reference identity, raw reads, ordinary stores, erasure, sparse holes, prototype lookup, the spelling boundaries, symbols, maps and a list under default rules. They reuse the test image helper with explicit language rules. The patch in `target/lst-llvm/v3/indices.diff` contains only the index changes and tests. The build owner is responsible for running those tests and comparing the third probe with Node. The v2 mismatch above is the pre-change observation.

## V4 correction for integer operands in number-based bitwise operations

The [managed arithmetic service](../../crates/lumen-vm/src/managed/dynamic/arith.rs) used the operand storage tags to select integer arithmetic before considering `COERCES_TO_NUMBER`. This was observable for two multiplication results, an integer length and a 32-bit value, or two integer-valued text conversions. The result could also silently influence a later operation. For example, a wrapped signed `INT32` carried into another integer addition can overflow where the intended JS number remains representable.

The v4 change puts the numeric conversion rule first for binary operators on primitive numbers. Other dispatch still handles BigInts, hooks, buffers, nonnumeric inputs and exceptions. [The shared rules](../../crates/lumen-vm/src/aot_abi/dynamic.rs) supply the checked 32-bit operation and signed or unsigned number conversion to both runtime and [IR constant folding](../../crates/lumen-vm/src/ir/opt.rs). The contract uses the existing flags and word format.

| Inputs or rule | Result in the proposed source |
|---|---|
| `COERCES_TO_NUMBER`, including two integer words | Both operands convert to binary64 first, then to the low 32 bits. Return `NUM`, unsigned for `>>>` and signed for the other binary operators and complement. |
| `UNSIGNED_BITS` | All numeric binary results use unsigned conversion. Existing integer complement behavior remains when this flag is used alone. |
| Two `INT32` operands under neither flag | Preserve signed narrow arithmetic and `INT32` output. |
| Wide integers under neither flag | Keep the existing 64-bit path with count reversal, domain errors, overflow handling and promotion. |
| `CHECKED_INTEGERS` or `MATH_DOMAIN_ERRORS` on a narrow operation | A negative **converted** right operand reaches the original domain error even on AND, OR or XOR, and even when the value is unused. |

The operation `Math.imul(-1, 1) >>> Math.imul(0, 1)` should yield 4,294,967,295. Shifting a wide integer one left by 32 on this path should yield one, and `~4294967296` should yield −1. A useful managed regression case uses the wide integer 9,007,199,254,740,993. Rounding through binary64 loses the low one, so XOR with five yields five. Taking the low word directly would produce four. The [constant conversion](../../crates/lumen-vm/src/ir/mod.rs) and unboxed integer conversion account for this difference.

[Result inference](../../crates/lumen-vm/src/ir/infer.rs) now distinguishes the two-operand policy from complement. The possible promotion of a wide left shift only removes a fact when this operation actually selects wide arithmetic. Primitive numeric operands may differ in width, while a value of unknown type stays unproven. Constant folding declines exceptional operations and dead-code elimination retains them. This also addresses a previous case where a checked `INT32` XOR with a negative right operand could disappear.

The live [numeric twin](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) reads each operand using its own machine type. It can reuse a 32-bit integer directly, round a wide integer through a signed conversion to double, or apply the existing wrapping conversion to a double. [Typed loops](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs) track the output kind separately when complement overwrites its source. Unknown numeric inputs can use temporary doubles after tag and exact-range guards. The original slot remains authoritative on any failure. The ordinary body can consequently accept pairs of integer tags under the numeric rules once it shares the corrected runtime. The live typed lowering and isolated v3 compiler had different starting points.

The source-only patch is `target/lst-llvm/v4/bits.diff`. The `bitwise_` and `complement_preserves_` tests exercise managed words, inference, constants, removal of dead code, aliases, instruction-local rules, mixed widths and failure paths. These are source expectations awaiting the build owner's validation. The scene counts above remain v2 observations.

## V5 comparisons when the compiler lacks a known double

The two existing v2 service profiles identify both the size and the kind of mixed integer work. The observer increments `mixed_ops` only for tags 4 and 5 in either order. The `INT32` cases are valuable for correctness and wider reuse. Their frequency is absent from that histogram.

| Workload | Comparison services | Mixed `INT` and `NUM` | Share | Strict equality | Less than | Other ordering |
|---|---:|---:|---:|---:|---:|---:|
| Village | 8,950,029 | 6,415,147 | 71.68% | 3,764,267 | 2,647,916 | 2,964 |
| Scene | 11,989,748 | 7,200,285 | 60.05% | 4,410,023 | 2,785,550 | 4,712 |

The two most frequently observed comparison sites in `distances` had 3,050,396 and 2,636,873 calls in the village. In the scene those sites had 3,051,084 and 2,637,472 calls. These return-address counts and the tag histogram are independent. In particular, several expensive sites already have a known double and could benefit from the earlier widening change. The v2 totals cannot predict how many additional calls v5 will remove.

### Which comparisons can stay inline

[The arithmetic service](../../crates/lumen-vm/src/managed/dynamic/arith.rs) uses `num_cmp` for two plain numbers under strict equality, ordinary numeric equality and ordering. The equality rule for loose coercion runs later. Object hooks, primitive conversion rules and special representations only matter when at least one operand is outside the selected numeric tags. [The comparison opcode](../../crates/lumen-vm/src/ir/op.rs) maps strict equality to numeric equality for this path and keeps identity separate.

The prior live [ordinary body](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) already widened an unknown operand when the opposite side was a proven double. With both types unresolved it recognized only matching `NUM` or matching `INT` tags. It could also leave a known integer versus an unknown double to the service. In `clearCorner` the v2 IR at lines 753342–753390 shows the two-unknown pattern.

The v5 [word comparison helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs) reads the two tags and payloads before writing any result. It handles the following cases.

1. Two doubles flow to the existing IEEE comparison. A NaN is unequal, satisfies `!=` and fails every ordered predicate. Both signs of zero compare equal.
2. Two integer tags use a signed I64 comparison. The ABI sign-extends `INT32` in its 64-bit payload. Integers above the exact double range remain distinguishable, including `i64::MAX` versus `i64::MAX - 1`.
3. With one double, the other operand alone passes through the [typed widening helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs). The guard accepts a signed `INT32` or a wide `INT` within ±2^53 inclusive. The original operand order is restored before comparison, including for `<`, `<=`, `>` and `>=`. Beyond the range, managed `order_int_float` supplies the exact result. For example, 9,007,199,254,740,993 exceeds the adjacent double 9,007,199,254,740,992 even though a conversion would round them together.

On any unsupported tag the numeric helper returns control to the existing service path with both slots intact. This leaves Boolean conversion, text, nullish operands, boxed values, BigInts, `FLOAT32` and hooks to their respective rules. Existing dedicated empty, Boolean and text equality paths still apply when possible. The join uses the normal Boolean store and release for a value comparison. A branch consumes the flag directly. The original cold-code policy remains in place.

The source-only patch `target/lst-llvm/v5/compare.diff` contains the comparison sites, shared tag classification and a generated-code regression test under `mixed_comparison_`. The matrix covers all seven numeric predicates, both operand orders, exceptional doubles, both exact endpoints, adjacent wide integers, mismatched types and service fallback. These are source expectations pending validation. A useful follow-up measurement is a fresh service histogram with the same game state and the uninstrumented binary size and time. Only that comparison can distinguish additional coverage from increased code size.

## Independent review of the later numeric paths

This is a source review of the live changes through V11. It adds no timings, execution results or emitted-IR counts. The V2 profiles above predate the change to JavaScript number representation. The findings below cover the shared numeric paths. Separate work on stream pipelines, buffer internals and compact BigInts needs its own validation.

### What the generated guards prove

| Area | Successful path | Why the fallback still matters |
|---|---|---|
| JavaScript numbers | The [JS rule set](../../crates/lumen-js/src/ir/mod.rs) selects `DOUBLE_NUMBERS`. Integer view elements up to 32 bits and lengths become `NUM`. [The runtime](../../crates/lumen-vm/src/managed/dynamic/library/bits.rs) rounds `fround` once through f32 and widens again. Both compiled `imul` paths wrap in i32 before signed conversion to f64. | Language rules still distinguish integral results, checked rounding, coercion and ordering. The module data rule alone cannot prove the types of arbitrary operands. |
| Numeric intrinsics | [Native lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/native.rs) requires the full native ID, supported arity and argument tags. For a library field, a numeric twin checks the current global cell and the receiver version with the retained native ID. The dependency walk includes nested calls and terminates on cycles. | A method flag, replaced global, changed field, getter, cold cache or incompatible rounding or domain rule can block specialization. The extrema reduction rejects NaNs and preserves the order of signed zeros. |
| Coordinates and captures | [Input analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/inputs.rs) follows copies. For `tileIndex(p)`, a candidate record requires the actual receiver shape, current readable slot and `NUM` value for each field. Duplicate reads use the same scalar input under matching argument, field and rules. [The caller](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) checks retained closures, unit, receiver mode and current captured words. | The original object remains owned by the caller. A coordinate pair cannot establish a framework ABI. Missing slots, stale records or a nonnumeric replacement require the ordinary body. Checking the current function also cannot prove that a subsequent lookup of `this.f` returns the same function. The live code rejects that assumption. |
| Indexed reads | [Packed access](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed.rs) requires a marked live view. A double index must convert exactly. Bounds use unsigned comparisons after the language index adjustment. The address uses the live backing pointer, byte count, offset and supported element width. A shortened fixed view misses even for an index in its surviving prefix. | Numeric `-0` can select element zero. Text `"-0"`, fractions, infinities, invalid indices and object keys go through the language rules. A length property also needs a valid prototype record and `LENGTH_SLOT`. A read-only view parameter must retain its owner across a nested numeric call. |

In [twin analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs), an unresolved `SetCell` disables the stable-cell proof. Marking only the writer's unit opaque had left a sibling closure free to use an obsolete function. The regression `a_set_cell_through_a_copied_capture_poisons_the_sibling_target` exercises that alias. A future refinement could limit invalidation to the reachable cell owners when every origin is proven. Retain the conservative rule for lost aliases.

### JavaScript boundary fixes found during review

1. **Map and Set keys.** [Key normalization](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) stores small integral numbers as `INT` for lookup. The earlier iterator exposed that internal tag. The new [collection_key](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) converts a key to a double only when the two representation rules apply and the result maps back to exactly the same integer. Insert `-0` into a Map and inspect the key in `forEach`. The key must be positive zero and `1 / (-key)` must be negative infinity. The source regression `unified_hash_keys_round_trip_as_numbers_only_for_double_hosts` covers both policies, a wide key and advancing after a normalized zero. Also exercise Set values, entries, NaN and numeric versus text `1`.
2. **Numeric text.** The old integer shortcut in [`text_number`](../../crates/lumen-vm/src/managed/dynamic/arith.rs) could erase the sign of `"-0"` or select integer arithmetic for two strings. Double-number rules now use the existing floating parser even for decimal integers. Check `1 / ("-0" * 1)` for negative infinity, `"1" % "0"` for NaN and `"9007199254740993" - "9007199254740992"` for zero. The source regression `text_operands_follow_the_host_number_representation` also covers a host retaining integer parsing.

These edits and regressions were present in the shared source at the end of the review. The integration run owns execution results.

### Remaining type-driven work

- [Typed arithmetic](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs) already borrows an unknown integer beside a known double when the result replaces that input. If profiles still justify it, extend this to an input proven dead immediately afterwards. Keeping ordinary live inputs promotable avoids repeated tag checks. Two unknown operands still need their own operation policy. A known `INT32` with `NUM` is a further opportunity if shared inference and every emitter agree on signed i32-to-f64 conversion.
- Measure failed guards by reason. If deduplication picks the cache record of a rarely executed branch, every call may fall back while another equivalent record stays warm. A bounded alternative lookup is safe only for the same global, rule set and member, with the same exact token and native ID checks.
- For a verified `ToFloat32` on a `NUM` under `DOUBLE_NUMBERS`, a demote followed by a promote can avoid an indirect call. Confirm bit behavior for signed zero, subnormals, infinities and NaNs against the existing runtime before expanding the unary list.

## Guarding the inner loop in `distances`

This design review uses the existing object logs, service records and live source. The program counters describe the two historical logs. The design has no measured speedup yet.

### Where work repeats

In `target/lst-llvm/scene.js` lines 1358–1391 the outer loop takes one index from a captured queue, checks the range and visits a list of offsets. The list happens to contain four values. An accepted neighbor changes the distance array and appends to the queue. The branch depends on both arrays, including earlier writes. The grid builder at line 1719 creates a `Uint8Array`. Other callers can supply a distance field. The operation must inspect the actual objects returned by construction, `fill` and other setup code.

| Existing service count in `distances` | V3 scene, unit 239 | V4 village, unit 238 |
|---|---:|---:|
| GetIndex | 7,977,515 | 763,117 |
| SetIndex | 1,527,133 | 0 |
| Next | 3,814,348 | 762,648 |
| Iterate | 762,821 | 762,648 |
| Intrinsic | 763,395 | 763,201 |
| Arith | 762,807 | 762,634 |
| All other services | 293 | 277 |
| **Total** | **15,608,312** | **3,814,525** |

The columns cover different workloads. Each sums one symbol in the corresponding `*-counters/sites.json`, respectively `lumen_local_135266543` and `lumen_local_135266542`. A service count omits successful inline work, generated helper calls and memory traffic. In V3 one `Iterate` site saw 762,771 calls. The busiest `Next` site saw exactly five times that count, consistent with four values and an exhaustion check. In V4 the two corresponding hot sites each saw 762,599 calls. V4 requested a frame cursor from the service and could read ordinary items directly until the terminal step. The [live cursor lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) also recognizes bare value lists at creation and checks a precise end inline.

The matching sequences are in `v3/scene.obj.log` lines 149369–149410 and `v4/village.obj.log` lines 14607–14648.

| PCs | Dependencies and effects |
|---|---|
| 53–61 | The loop carries `head` in r8 and `tail` in r9. r11 first owns the queue, then receives the numeric result of `distance[i] + 1`. r10 holds `i`. |
| 62–66 | Load the captured offsets, make an iterator in r12, request a value in r11 and branch on r13. Enter the cleanup scope only for a successful step. |
| 67–72 | Compute `next` in r16. Read the input field, branch on strict equality with r6, then read the distance array and test the sign. |
| 73–84 | Reload `distance[i]`. Write `distance[next]` at 75. Read the captured queue into r17 at 76. Compute the old and new values of `tail`, then write `queue[oldTail]` at 84. |
| 85–94 | Leave the scope. The exception path closes the iterator and rethrows. Ordinary execution loops to 64 until exhausted, then increments the outer counter. |

### What the live compiler can already do

[Typed lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs) can keep supported indexed results as doubles under `DOUBLE_NUMBERS`, use one as the next subscript and emit numeric arithmetic and comparisons. [Dynamic lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) can resolve a primitive `TypeName` without the intrinsic service. [Private iterator analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) considers original operands and handler paths. The actual iterator word and saved position still control each step. [Packed indexing](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed.rs) normally checks the receiver, backing storage, width and subscript separately for each access. The [contiguous planner](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed/contiguous.rs) explicitly rejects `Enter` and `Leave`. A private cursor, conditional indirect stores and a changing outer limit also fall outside its current counted-loop model.

**A live ownership change targets two reused registers.** r17 is both the temporary queue owner at 76 and the next load destination at 68. V4's hottest intrinsic site had 763,152 calls and its remaining GetIndex site had 763,117. The difference of 35 also equals the difference between outer arithmetic and inner iterator creation counts. A retained queue word is a plausible contributor because `emit_helper` refuses a counted read destination. Return addresses alone cannot establish the failed guard. The live typed path now calls `Lower::vacate` after the numeric guards, also relevant to r11 at 59. [The shared release logic](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) leaves plain slots alone, consumes one shared owner and resets its physical word to NIL so that a later spill or teardown cannot release it again. Last owners and sticky counts retain the `Clear` service. This still leaves the temporary capture copy and the corresponding reference traffic.

### Private cursor loop design

Add a bounded private value-iteration plan beside `contiguous` on the forward edge into a typed loop. In this example the edge is 63 → 64. Use the existing [ordered loop emitter](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed/contiguous/ordered.rs) for the model of checked spans, block parameters and a retry at the current iteration. Share its helpers. The initial version can handle short forward branches, a numeric carry and a terminal group of checked stores. No function name, offsets, register numbers, loop length or game-specific array kinds enter the selection rule.

1. **Keep the real iterator setup.** Require the private scratch assignment, a live `REF` with `FRAME_ITEMS` via `item_view`, a valid position and a supported value source. A marked reference can also hold a typed view. Begin with ordinary dense scalar words and validate the readable range and each element's numeric tag. A hole, changed view or ambiguous end goes to the existing step. A later typed-source extension can use `scan_span` and a physical position. The [runtime cursor](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) retains responsibility for hook resolution, hole semantics, invalid views, closing and exhaustion.
2. **Prove the control flow and ownership.** Walk normal edges with `Flow` states and check handler liveness separately. Accept a balanced cleanup scope only when every successful operation inside is nonthrowing. Reject alternate entries, escaping iterators, calls, suspension, unknown effects and observable temporary values. Apply `Clean`, `Ends::free_at` and physical ownership checks to bypassed writes. Any required releases happen before borrowing pointers. Preserve r14, the source and exception slot, across ordinary steps. Borrow a captured receiver only through a checked `capture` and `cell_word` with a live owning closure and stable cell. Verify the cell's actual REF and direct view. This allows the temporary queue reference at 76 to stay out of dead r17.
3. **Prepare each unique view once.** Use `packed_parameter` or the equivalent checked captured word, `scan_span`, `checked_count`, `ELEMENTS` and `check_store`. Keep the owners live. Decline unsupported, detached, shortened fixed or otherwise invalid views. Guard the language rules per instruction. Cache base, current count, kind and write permission for the region. Use one exact index conversion for each computed key, with the language index adjustment and a separate bounds proof for each distinct span. Reuse the checked address for a later store to that same element. Avoid generating every combination of element kinds.
4. **Carry numbers without inventing types.** Use the typed SSA value when present. A comparison can borrow a widened r9 without promoting it, so otherwise require a live NUM word on entry. A skipped branch retains the old carry. Resolve a primitive type-name test only from the actual scalar proof and the module's declared spelling, with no escaping text temporaries. [The JS update lowering](../../crates/lumen-js/src/ir/expr.rs) can emit a BigInt branch for a used postfix result. Preserve the original conversion, old index and floating increment. Leave BigInts, coercion and alternate rules to their existing implementations.
5. **Commit a complete step.** Keep both short-circuit branches. On a taken update, check the later queue index and both store conversions before committing the earlier distance write. Permit no guard failure, reference release or user call between the first and last write. Store in program order with the shared `store_bits` conversions. Preserve load order even when two different views alias. In particular, reusing the range test's `distance[i] + 1` across iterator creation or preceding writes is unsafe without a proof that no hook or overlapping write can change the value. Repeated and zero offsets are legal.
6. **Resume precisely.** Carry the current physical cursor position and numeric state as block parameters. Advance only after a completed or skipped step. At a miss, save the first unconsumed position and the carry after earlier completed steps. Restore the expected SSA value or tagged frame word according to the header's state. Rejoin the scalar `Next` block beyond the entry guard, including for the final exhausted step. This preserves the existing close and exception edges and avoids repeating setup, a write or an increment. A general whole-function retry would be unsafe after any store.

### V15 candidate and limits

The source-only patch `target/lst-llvm/v15/next.diff` contains the dispatch in `body/typed/packed/contiguous.rs` and the new sibling of `ordered.rs` at `contiguous/iteration.rs`. Its working files under `target/lst-llvm/v15/next-src` start from the live counted-loop implementation. The patch excludes the probes and this report. Compilation, execution, selection in actual game IR and timing remain with the validation owner.

The implementation admits a direct forward edge from a private value `Iterate` to `Next` with a false branch to the loop exit. It handles a balanced cleanup scope, forward comparisons taking a path straight back to the header, one optionally carried double, checked read-only captures of packed receivers, and at most two ordered stores of the same element kind. The receiver can be mutable. Only its owning slot or captured cell must remain stable. The plan also accepts a numeric reduction without a store. The code budget limits the backedge distance to 64 instructions, the arithmetic, read and skip sequence to 20 steps, and the number of indexed receivers and indexed reads to four each. Existing packed lowering, zero-based indices, double-number semantics and uniform rules are required. The plan declines a surrounding handler, field-role dispatch, suspension in the body and any unsupported instruction on the chosen path.

| Decision | Source-level guarantee |
|---|---|
| Keep the existing iteration protocol | The frame must hold the actual marked live owner and an integer scratch position. `item_span` separates a packed source from an ordinary readable word prefix. `item_number` requires a NUM word at each position or reads a supported checked packed element. Every step loads the current value, including after an earlier store through an alias. |
| Keep references valid | `Ends::free_at` checks bypassed temporaries. The entry guard examines physical words where `Clean` cannot rule out ownership. A counted temporary takes the scalar path. The current frame and closure keep the original owners. No successful step changes them. |
| Keep type changes local | Stale unboxed integers cannot enter as doubles. The planner records numeric inputs even when they are used only by `TypeName`. It folds strict comparisons of proven short ASCII text using the language's declared number spelling. The tests vary that spelling. |
| Preserve prefix effects | The compiler rejects a read or a new dynamic condition following the first planned store. Every selected key is converted and checked first. One kind dispatch selects the entire group, and `commit_group` prepares all addresses and conversions before writing in source order. A skipped branch keeps the old carry. |
| Retry exactly one step | The miss block supplies the current position and the value carried into this iteration. A completed step supplies the incremented position and updated value. The join writes the cursor position and restores the correct SSA variable or physical NUM word. The original scalar header then executes the pending or terminal `Next`. |

For a concrete failure case, the [independent probe](gather.js) starts with prices `[1, 2, -3, 5, 2147483647]`, consumes keys `[1, 0, 1, 1]` and has room for only two log entries. On the third item the second store would be out of bounds. At the retry point the first two updates must be visible, the next position and count must both be 2, and price 1 must still be 5. JavaScript then performs both remaining updates, ignores the two out-of-range log writes and finishes with price 1 equal to 23, a count of 4 and log `[1, 0]`. Applying any accepted update twice changes the result.

The Rust test filter `private_next_` covers carry representation, guarded language spelling, invalidating effects, control-flow rejection and an interpreter test of the emitted key checks and grouped stores. `gather.js` covers the broader program behavior, including holes, an object key, typed input aliased by a store, overlapping output views, a custom iterator's close hook, mixed element kinds, coercion and a BigInt counter. Compare each line with Node. Matching output alone permits an entirely scalar run, so verify code selection and guard outcomes separately.

### How to validate

Use independent examples with changed list lengths, holes, a getter or throwing iterator, a nonnumeric item after several successful updates, repeated keys, overlapping subarrays, a shortened fixed view, numeric negative zero, a fractional key, a second store out of range and a live old reference. Compare the entire arrays, callback and close counts, carry and exceptions. Include a negative compiler case for a body containing a callback. Check emitted IR for a single span preparation per distinct receiver on the entry edge, no service call on the successful inner backedge and an exit carrying the unconsumed position. Count guard failures by reason on the same workload before comparing uninstrumented runtime and code size. If entry overhead dominates short iterations, next consider hoisting descriptor guards across an enclosing loop only when the entire intervening path is proven free of invalidating effects.

## V16 frame lifetime and zero stores

### Profile and scale

The existing V7 `counts.json` and `sites.json` files under `target/lst-llvm/v7/{scene,village}-counters` count service entries. The separate `*-samples/self.json` files attribute samples to the executing symbol. The entry counts include successful and slow operations. Self samples exclude work in callers and callees, including argument preparation, inlined ownership changes and destruction.

| V7 workload | Clear entries | All service entries | Self samples in `lumen_d1_clear` | High-frequency Clear return addresses |
|---|---:|---:|---:|---|
| Scene | 11,147,029 | 48,487,590 | 5 of 3,376 | `lumen_local_135266872` + 7,376 had 1,440,747 calls. `unproject` + 3,846 had 937,166. |
| Village | 2,314,851 | 16,447,200 | 2 of 937 | `grid` + 52,524 had 743,600 calls. `canWalk` + 2,977 had 743,599. |

One return address may serve several registers. These counts do not identify the last owner, the precise IR instruction or a potential speedup. The live source already uses [physical ownership analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/owners.rs), inline decrements for shared references and a module-local range cleanup helper. V7 predates these changes.

V7 `village.obj.log` lines 10810–10836 show 14 registers in `canWalk`. It copies a nil receiver into r11 at PCs 2, 13 and 19 and moves a single result from r3 at exit. Under the live frame contract, an ordinary successful single return with this register count and no private extras must reset 20 words, or 320 bytes, including seven scratch words. In `scene.obj.log` lines 144403–144436, `unproject` uses 19 registers, with numeric argument copies at PCs 9–11 and an allocated result at 29–31. Its corresponding tail spans 25 words, or 400 bytes. These sizes describe ordinary frame returns. A successful numeric twin may bypass the frame entirely.

### Candidate in `target/lst-llvm/v16/life.diff`

The overlay modifies [ordinary body lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) and [word helpers](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs). It uses existing IR, ABI and ownership checks.

* A last-use copy can leave its plain source untouched when `Ends::ends` excludes every later read, handler, parameter and named local. A transferred owner still gets a full NIL at the source. A dead nil definition can likewise omit its store after proving the old word uncounted. Observable nil definitions still write the entire word.
* An immediate whole-slot overwrite releases its old owner through `direct::release`. A shared old owner needs one decrement and no intermediate 16-byte reset. The caller must commit the complete new value before any service, guard exit or frame observation. Last owners and sticky counts still use Clear. An SSA-only result can stay unspilled, so `direct::vacate` must continue to erase an old counted handle there. Range step outputs now consult `known_plain` before vacating.
* At loop entry, `Clean::entering` selects dead words. Only unnamed runs of up to four can bypass cleanup if their actual tags prove every word plain. The extra name check protects a debugger-only local whose scope starts later, beyond the point examined by `Ends::free_at`. The guard deliberately ignores facts that become true only after cleanup. Functions that switch rule sets keep the usual rule recording.
* The epilogue preserves the entire NIL tail required by `RETURNED`. A NIL tag alone says nothing about position or field-site metadata in the other bytes. The shared helper checks four tags only when four full slots remain. Plain runs get 64 bytes of packable zero stores. Mixed groups and short tails release in ascending order, re-reading each slot and reference count at its turn. For the 20-word example this permits five group decisions on an all-plain path. Mixed groups incur an extra tag scan, so their timing matters.

The four `word_cleanup_` tests exercise a future debugger scope, exact memory bounds, dirty NIL metadata, aliasing across groups, last and sticky owners, release order and the missing intermediate store on a shared overwrite. [life.js](life.js) independently exercises reused frames, member returns, handler reads, closures and missing arguments. This review used source and existing profiles only. The validation owner should compare each output line with Node, inspect emitted stores and branch counts, and time uninstrumented runs against the same live source without the overlay.

## V17 integration audit of record results and loop cleanup

The [numeric record analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/records.rs) identifies a fresh object made from distinct literal ASCII keys and double values. It retains the defining instruction for each key. A change to the layout or a join losing a key fact prevents projection. A read requires a known column, matching text units, no field roles and an ordinary value lookup. The private return carries status and the component doubles. That preserves negative zero and avoids creating an object address that could escape.

I found no extra ownership defect in the record handoff on the reviewed paths.

* The ordinary caller must pass the retained closure identity, function index, receiver convention and argument guards. A failed call uses the original body. The successful path is unavailable during typed overlay lowering, where continuing at a later instruction would also have to restore SSA values.
* The unpacker follows only aliases, the non-null branch around a failure, and reads of named columns. A copied scalar inherits its column. A later write replaces the corresponding destination entry. `Ends::ends` checks each surviving object alias, including exception edges, parameters and named locals. The plan declines a skipped loop-entry release. It still goes through ordinary edge selection when resuming.
* The caller writes each destination once, releasing the physical value present before the call. A dead object alias becomes NIL. Every alternate continuation starts with conservative [owner facts](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/owners.rs). In the ordinary path `hand` transfers an owner and zeros the source. It may keep the physical source intact only for a proven plain dead value. A closure built aside in scratch has no ownership or inferred type fact and therefore keeps the full transfer.

There was a separate **debugger visibility gap** in packed loops. An instruction can reset a temporary to NIL inside a successful iteration followed by a scope exposing the same slot by name. With no subsequent guest read, the loop's semantic liveness omits that slot. `free_at` checks names visible at the header only. The plain word previously in the slot could survive even though the ordinary path writes NIL. The proposed guard reuses V16's `unnamed_range` for reset spans and individual empty assignments in both planners, including copies. It checks each write before a later definition or branch merge can obscure it. A named reset keeps scalar execution. The probes `word_cleanup_counted_loop_keeps_named_resets_and_nil_copies` and `private_next_keeps_a_reset_for_a_future_debugger_scope` distinguish named and unnamed cases.

The separate `target/lst-llvm/v17/recordaudit.diff` also fixes test construction. `Builder::finish` resolves branch operands as labels. Raw instruction numbers used by two record fixtures and an older projection fixture could fail before analysis. The first hunk targets the historical V12/V13 projection test only. The second repairs record tests from V13. The two packed-loop hunks require V16's helper. This was a source audit. Compilation, behavior and timing remain with the validation owner.

## V18 follow-up on checked keys in nested loops

### Evidence from V7

The V7 object listings for village unit 238 and scene unit 239 have the same search loop. In `src/simulation/pathfinding/search.ts` lines 25–45, `open` is a byte or signed 32-bit view, while `distance` and the captured queue normally use signed 32-bit views. The other captured input is an ordinary array of offsets. The JS bundle in `target/lst-llvm/scene.js` lines 1358–1392 has no type annotations. The executable must check the actual objects, subscripts and iteration protocol.

| V7 measurement in `distances` | Village | Scene |
|---|---:|---:|
| Self samples in the function | 61 of 937 | 34 of 3,376 |
| Intrinsic site +20,995 | 763,152 | 763,345 |
| GetIndex site +19,138 | 763,117 | 763,309 |
| Arith site +10,786 | 762,634 | 762,807 |
| Iterate site +11,028 | 762,599 | 762,771 |
| Next site +18,579 | 762,599 | 762,771 |

Sources are `target/lst-llvm/v7/{village,scene}-samples/self.json` and the corresponding `*-counters/sites.json`. These samples and return addresses describe the older optimized objects. The addresses do not identify which guard failed. The five hot sites account for 3,814,101 and 3,815,003 service entries respectively. Setup, including the other iterator over the initial points, occurs far less often.

The separate unoptimized LLVM listings `v7/village.none.ll` and `v7/scene.none.ll` place 11,269 lines between the start of this definition and the next definition. Village starts at line 768430 and scene at 1078567. In village the loop carries `i` as `%3345`. The add at line 773518 produces `%3490`, used as a key by two loads and a store. Lines 773537, 773924 and 774680 each start a saturating conversion of that same value. The final queue write also converts `%3490` as a payload, with six integer alternatives starting around 775814. Those alternatives are mutually exclusive. The repeated code increases the unoptimized body size even where LLVM can share work.

### What changes in the newer lowering

* The double-number policy can keep the result of `queue[head]` as a numeric SSA value for the next lookup. Ordinary typed writes can vacate an old counted destination. This matters when r11 changes from an owner of the queue to the arithmetic result. A comparison or typed operation that misses still has a route to the ordinary body.
* The private cursor path checks the real iteration source. The V15 region can move receiver and view guards out of the inner loop, borrow a captured receiver, and keep the cursor and numeric carry in registers. Its key cache already shares the conversion of `next` between the two distinct views. Bounds must be checked once for each distinct count. The later write to the same distance span can reuse that result. The ordinary setup and terminal step remain in place.
* [Frame ownership analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/owners.rs) and the debugger checks still govern entry. A remaining counted temporary can decline the region. An unexpected iterator or item, a bounds failure, incompatible writes or a live temporary can require scalar work. This review has no newer runtime hit counts.

### Incremental patch

The proposed `target/lst-llvm/v18/distances.diff` changes only [iteration.rs](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed/contiguous/iteration.rs). Two general rules apply to any admitted private numeric iteration.

1. For an input key unchanged throughout the region, call the existing `item_index` before the loop and retain its exact integer and separate bounds proofs. This moves the subscript check of `distance[i]` out of the conditional update. The load remains at the original step because another view or a repeated index could have changed the element. A key depending on the carried input, current item or an intermediate result stays inside the loop. If an invariant key on a conditional path is invalid, take the ordinary path before any step has committed. The program still decides whether that access executes.
2. An exact array key can later be a value stored in an integer view. Once the key has passed `index_from_f64` and the span check, the low 32 bits of that integer implement the existing lenient conversion. Byte and half-word writes further truncate those bits. The queued `next` value is such a key. This removes a second floating conversion and the magnitude test and exceptional branch in `wrapping_i32` for that value. A different value still goes through `store_bits`. Float writes use the original double, preserving the sign of negative zero. Clamped, wide and checked narrow stores retain the existing restrictions.

The new `private_next_hoists_only_immutable_input_keys` and `private_next_reuses_checked_keys_only_for_integer_stores` tests cover the carry before and after an update, two different capacities for the same key, failed guards before a write, high unsigned values, floating negative zero and the conversion count in generated code. [gather.js](gather.js) also puts the checked key into a different output view. Source and diff inspection are complete. Execution, selection in game IR and timing remain with the validation owner.

### Next measurements and remaining work

First count entry successes, positions consumed and exits by reason at the private loop. Distinguish a missing compile-time plan from a rejected entry and a late scalar retry. Count the physical ownership rejection separately, especially for r17 after a previous scalar queue update. At roughly one successful queue append per outer iteration, hoisting the conditionally used `i` key could move almost as much work as it saves. The direct reuse of the checked `next` payload removes work on each matching integer append.

If successful entries dominate, inspect the optimized object for repeated kind dispatches. A useful next experiment is to decode the width once for the first writable view and reuse it after testing identical runtime kind on the second. Validate each backing store and count independently. Avoid cloning every combination of input and output kinds. The outer loop still reloads captures, resolves iteration and performs guard setup for a short inner loop. Hoisting those guards requires a larger effect-free region with a precise return to scalar execution at the current queue head and iterator position. A callback, mutable prototype, resizing operation, count-changing write or unresolved release invalidates any cached raw view. Neither the original TypeScript union nor the map's border justifies removing the checks.

## Earlier optimization targets and where to measure them

### 1. Validate typed length comparisons in the loop

In `src/world/world.ts`, `relief` scans a height array forwards and backwards. The forward loop starts at zero and compares to `height.length`. The Studio bundle contains this loop near line 826. Its accesses at `i - SIZE` and `i + SIZE` intentionally use `?? 0` for out-of-bounds results.

The first isolated compiler wrote an `INT` for cached length because JS then omitted `DOUBLE_NUMBERS`. A JS numeric literal normally starts as `NUM`. The v2 lowering accepts the integer as shown above. In `v2/village.speed.ll`, block 1514 in `relief` merges the cached count from block 1503 with the arbitrary field and service results. The range check `%1521` remains before the integer conversion `%1537`. The live double-number path now provides a double for the cached count. Inspect the merge after optimization to see whether successful iterations still reload the tag. The other paths still need the guard.

The general body also has a smaller opportunity. In the isolated snapshot, `body.rs::increment` lines 2029–2049 construct a destination check and dispatch for three numeric kinds even if the current block already knows the source tag. Reuse the existing floating add and destination overwrite logic when `tag_of(src)` proves `NUM`. Read the payload before writing when the operands alias. Keep the integer overflow paths and all dynamic conversions. Count eligible sources first. The remaining 200 simulation sites include shared fallback code, so that total overstates the opportunities for deleting calls.

### 2. Carry numeric field values through guarded code

The `Point` definition in `src/world/footprint.ts` only requires numeric `x` and `y`. A `Site` extends it with `kind` and an optional owner. The host declaration in `src/engine/ember.d.ts` describes an independent `Vec2`. Studio `tileIndex` near line 811 evaluates `p.y * SIZE + p.x`. Projection in `src/world/land.ts` reads each coordinate twice, and ground projection in `src/world/elevation.ts` writes the returned coordinates. These are useful cases for guarded arithmetic, including objects with extra fields or reversed insertion order.

The general body already checks the exact cached shape, readable or writable storage and scalar tag. First retain the loaded numeric value in SSA on the successful edge through its next arithmetic use. Reuse an earlier receiver check across adjacent reads only when the path between them cannot run user code, release the receiver, mutate it through an alias, change its shape or move storage. A getter, proxy or failed check must preserve the order of the original reads and invoke each effect exactly once. For example, evaluating `p.x` before a coercible `p.y` has finished multiplying would be observable. Keep the existing service for misses. Clearing or retaining an overwritten managed reference still matters.

Only a proven local allocation can be scalar-replaced without a guard. Reject escaping references, identity tests, object enumeration, prototype changes, aliasing stores and calls that can retain the object until the optimizer can prove them safe. No code path should assign a vector ABI from a variable name, the mere presence of two fields, or a declaration file.

### 3. Specialize known intrinsics and indexed storage

In Studio the most frequent `Math` spellings are `floor` (145), `min` (133), `abs` (127), `max` (107) and `round` (74). Prove or guard the actual callable against its registered intrinsic and verify arguments before lowering. JavaScript permits replacing a global or a method. Retain the original argument evaluation order, exceptions, negative-zero behavior and NaN handling. Reuse [the numeric library](../../crates/lumen-vm/src/managed/dynamic/library/math.rs) and [ECMAScript helpers](../../crates/lumen-common/src/ecma_math.rs) as the semantic reference. A spelling alone cannot justify an unconditional LLVM intrinsic.

The game also constructs typed arrays. An ordinary array of nullable `Cell` records in `world.tiles` has a different storage contract from `Uint8Array`. A raw indexed load needs an approved live view, element type, byte offset, integer index and an unsigned bound check. Revalidate after calls that may detach, resize or substitute the buffer. A store additionally needs the defined conversion and writable storage. Preserve the edge cases in `relief` above, including the edge tiles.

### 4. Use optional TypeScript facts for prediction

For direct TS inputs, consume the original source already supplied by `bundle_visiting` under the existing `typed` feature. Associate [`TypeTable`](../../crates/lumen-js/src/typescript/table.rs) entries by resolved module identity and byte span. Treat them as candidates for selecting guards. Never copy a frontend tag bitmask into the managed ABI. For example, the checker uses bit 4 for a number while [the dynamic ABI](../../crates/lumen-vm/src/aot_abi/dynamic.rs) uses tag 5 for `NUM`. `Op::Typed` is also unsuitable for an untrusted hint because failure can raise a type error.

For a prebuilt bundle, only consume external facts if there is a verified source-to-bundle mapping tied to the exact source and output content. Otherwise continue with ordinary shared inference. Validate the optional path with direct TS and equivalent stripped JS, wrong declarations, cross-module mutation, a stale map and a build without `typed`. Keep the failure path in compiled managed code.

### 5. Separate data initialization from gameplay

Measure the module initializer independently. The [JS object emitter](../../crates/lumen-js/src/ir/expr.rs) already groups up to 16 ordinary named properties into one creation operation. Larger objects may require many separate definitions. A possible next step is a shared representation for initializing fresh, mutable lists and records from a constant description. Reuse the image pool for primitive data. [Image composite constants](../../crates/lumen-vm/src/managed/dynamic/image.rs) are frozen and shared, so substituting one of those directly would change JavaScript semantics.

Require purely literal children and retain insertion order, key semantics, holes, property descriptors and fresh identity for every evaluation. Exclude computed keys, spreads, methods, accessors and special prototype handling until proven equivalent. Test nested repeated literals by mutating one instance, enumerating keys and observing another instance. Measure startup time, object size, peak compiler memory and normal frame work separately.

## Acceptance criteria

This review covers source inspection, token counts, direct examination of the listed LLVM bodies, archived measurement reports and the regression code. The consolidated validation run owns builds, test execution and any later live-tree results.

Compare the same program and optimization level before and after each change. Examine named functions as well as total service call sites. In `relief`, look for a loop-carried numeric value and an increment that no longer writes a tagged activation slot on every successful iteration. Count dynamic fallback hits separately from static call instructions. A cold fallback can remain in the file even when the hot path never takes it. For the simulation and scene, compare the state line with Node, excluding the timing object. For the Studio entry, verify host calls separately in a compatible Ember host. A verified LLVM module alone establishes compilation quality only.
