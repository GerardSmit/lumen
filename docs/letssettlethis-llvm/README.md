# Improving Lumen LLVM with Let's Settle This

This is a record of an optimization review of one game, from starting revision `16c2687e`. The timings and counts belong to the builds named beside them.

## Result

The [latest six-round comparison](validation.md#six-rotating-rounds-through-v57) measured **562.5 ms versus Node’s 114 ms** for the village and **2,235 ms versus 664 ms** for the scene. Lumen still takes **4.93× and 3.37×** as long, respectively. All 56 recorded outputs including warmups matched. First draw remains the largest scene cost. A recording engine handles the drawing calls, so these numbers cannot establish rendered FPS.

[The V57 replay](results/v57-profiles.json) agreed with Node after all 700 village updates and 770 scene updates, including separate comparisons of graph details, lookup tables, drawing commands and upload bytes. The separate [indexed getter failure on V57](validation.md#v57-temporary-records-captured-values-and-callback-identity) was fixed in [V60](validation.md#v60-indexed-properties-method-fields-and-loop-exits), which also passed both replays. On the [larger game snapshot](validation.md#v52-on-the-larger-game-snapshot), V52 matched all 1,470 updates, 88,644 commands and 16,126,608 uploaded bytes.

**The first complete command match was V37.** All [59,700 commands and 13,986,288 upload bytes](results/v37-draws.json), the additional snapshots, all four typed lookup tables and both saved states agreed. The compiler specialized 797,628 calls that passed a map lookup and typed view into the coordinate calculations. See the [map and math analysis](validation.md#v37-a-complete-command-match-and-a-measured-map-hit) and [full V37 receipt](results/v37-profiles.json).

**All 1,470 serialized updates also matched in [V38](validation.md#v38-every-recorded-update).** Each replay compares the original saved states and the fingerprints of the full state after every update. The scene additionally checks the lookup tables, command arguments and uploaded data. The [validation record](results/v38-profiles.json) identifies the diagnostic programs separately from the timed objects.

Use the earlier scene timings for diagnosis. Through V28 the four typed tables contained the wrong number of elements. V31 restored every byte. V33 still had 11 small differences in submitted positions despite matching the simulation state. A [single-import experiment](results/v33-scaled-draws.json) isolated the distance calculation, and the compiler now uses a shared scaled norm for JavaScript. Keep the extra checks when evaluating later candidates.

### Earlier timing series

Five interleaved rounds reproduced the reported simulation slowdown. On the original 260 × 260 map, the corrected Lumen baseline used a median **3,161 ms** across generation, construction and production. Node used **120 ms**, a gap of **26.34×**. The first three compiler and runtime batches reduced that to **1,952 ms**. Both village states matched Node exactly. See the [timing table, raw sample location and environment](validation.md#reproducing-the-reported-slowdown).

In the [six-round village series](validation.md#six-rotating-village-rounds-through-v11), V11 measured **1,509 ms** against 4,057 ms for the corrected baseline and 152.5 ms for Node. These medians give a **2.69×** speedup and a remaining **9.90×** gap. All 49 state comparisons passed. CPU activity was higher and more variable than in the initial series, so the ratios use only results from within the same measurement run.

Across [five interleaved rounds of the scene](validation.md#five-rotating-scene-rounds-through-v11), median total time fell from **35,734 ms** to **7,441 ms**. Node needed **737 ms**. All 36 executions matched the original simulation and counter checks. First draw accounts for most of the remaining gap and took 5,739 ms on V11 versus 573 ms on Node.

The separate scene benchmark times construction of the scene and its first draw, followed by 60 updates and draws after 10 warmup iterations. Its engine counts operations. It makes no GPU submissions or audio calls and reports no display frame rate. Both complete village states and the engine counts have to agree with Node. The actual Studio entry also compiled to a native x64 object. It requires the Ember host to run. The standalone driver reaches its first read of `ember` and reports the missing global.

The input, execution and validation details are in the [integration report](validation.md). **Head** is the historical comparison. **Before** includes local work already present. **Isolated** is the first controlled optimization pass. **Keyed** enables the concurrent numeric-key fix. **Basekeys** is the earlier compiler with just the prerequisite fixes for successful simulation. Native files and measurements are under `target/lst-llvm` on the build PC.

## What the game tells us

The executed work shows where to spend optimization time. V2 cut the scene’s static service sites almost in half yet removed just 1.37% of executed service calls. On the same scene the next two batches reduced executed entries from 494,726,488 to 63,293,196. The [measured call counts and profiles](validation.md#v4-typed-access-and-cursor-results) separate startup, simulation, first draw and later frames. Optimizing by the size of the LLVM dump alone would have put most effort into the wrong code.

The project entry is `.ember/village.js`, built from `src/studio.ts`. The similarly named `.ember/perf/village.js` exercises the simulation. The scene workload uses a counting engine. All three are JavaScript bundles. TypeScript's annotations have already been erased. In the Studio input the lexical review counted 483 `.x` accesses, 488 `.y` accesses, and 1,024 strict comparisons, including 207 immediately following `.kind`. These counts identify code worth investigating. The compiler must establish each value's type and identity independently.

### Where the time goes

The starting point was a JS program doing repeated small operations through the managed runtime. The CPU profile and runtime call counters tell complementary stories.

* The V2 scene made 56,007,228 native-method lookups for `Math.imul` in `hash`. V7's diagnostic observed 14,001,755 successful calls to a numeric version of `hash`. There were 52 ordinary entries. The body needs a guard on the actual intrinsic and an implementation of JavaScript's conversion to a 32-bit integer.
* The simulation built 746,180 numeric coordinate pairs. On the first runtime they all missed fixed field storage. A change to the shared layout transition budget, with the V2 program object left unchanged, moved all of them to fixed slots. The median fell from 3,112 to 2,836 ms in the [controlled relink](results/shape-village.json).
* The V11 first-draw profile found 170 out of 1,693 samples in `noise`. A further 47 were in `mix`. These functions look numeric in JavaScript. Their calls go through captured variables which can change. Keeping the caller in machine registers requires checking those variables too.
* The V11 simulation still spent time in `grid`, `canWalk` and `distances`. Dynamic service counts alone understate the arithmetic, checks and copies inside generated functions. Conversely, a high count of a very short service can overstate its cost.

The [V60 diagnostic](results/v60-profiles.json) counted 2,652,354 runtime calls in village and 6,813,535 in scene. The corresponding V2 counts were 66,208,423 and 494,726,488. A reduced count alone cannot predict speed. The V57 six-run native profile attributed 2,058 of the 3,884 samples in generated scene symbols to functions above 1,500 unoptimized blocks. In village it was 526 of 1,154. This is the threshold above which Lumen limits the LLVM optimization pipeline. The correlation uses the original speed objects and block counts from separate diagnostic builds of the same bundle.

| Runtime observation | What it explains | What to measure next |
| --- | --- | --- |
| `grid` left its numeric loop at 743,600 indexed reads | The next instructions test for an empty tile and then read a field. Numeric and object operations share a loop. | Exits and elapsed production time when the element remains tagged and neighboring arithmetic stays in registers |
| The scene used 6,813,535 services and still entered direct helpers 18,097,502 times | Many fast calls perform guard work and register transfers without a runtime service. | Time in the original guest functions and copies after eliminating transfers around proven calls |
| A method field cache removed 639,288 service calls between V57 and V60 | A cache can identify a slot without freezing a mutable function. | Per-phase time for the same executable paired against Node |
| V57 created 439,421 numeric coordinate records in scene and 1,834 in village | Eliminating allocations is most useful where fresh records still reach only field readers. | The count and cost of allocations that remain after accounting for identity and aliases |

### A point through the compiler

In the game, `rotate` returns a new point from one of four branches. Both `project` and `unproject` immediately read the two fields and return another point. The baseline simulation IR contains all four allocation sites plus a general call helper and two field reads in each consumer. The record review found 445 object creation sites, 177 with two fields. An initial scan flagged 82 possible `x, y` pairs. Reused registers and control flow can invalidate textual matches. No optimization relies on that count or on those field names.

For comparison, `core.inputMouseWheel().y` has the same apparent result shape but a different proof obligation. Studio reads a global object, then calls a method. The engine adapter can supply a typed result or write through a destination buffer. Lumen cannot assume this is the same function as a registered module export. Passing a signature file alone cannot freeze a global or prove the conversion is free of side effects.

## What changed in Lumen

| Area | How generated code or the runtime changes | Condition that preserves behavior |
| --- | --- | --- |
| Numeric records | Let the layout root admit more first keys. Materialize fields in their existing runtime slots. A controlled relink took fixed-slot coverage from zero to all 746,180 numeric coordinate pairs in the simulation. | Preserve deeper transition limits, independent identities and the total shape budget. |
| Temporary objects | Pass checked components directly through creation, calls and immediate field reads. Materialize a fresh result when ownership becomes observable. | All paths must agree on layout. Never merge escaping identities. Unobserved component updates require an exclusive owner. |
| Closures and callbacks | Forward proven immutable values, use checked closure and capture identities and borrow current callback elements. | Stop at aliases, exposure, hidden side effects or inaccessible storage. Observe each current element after the preceding callback. |
| Lookup caches | Track several receiver layouts and reload the current data or method on each hit. Check the actual key, property descriptor and any relevant epoch. | Preserve accessors, custom keys, inherited properties and changes to a watched prototype. |
| Dynamic array access | Check the current backing buffer, element size, byte offset, live length and integral key. Emit native loads and stores on hits. | Preserve the old reference until every guard succeeds. Recheck the live view before use and retain the runtime for conversion or bounds failures. |
| Arithmetic and native calls | Lower proven modulo-32 arithmetic, `Math.imul`, simple numeric predicates and rounding directly. | Match the real intrinsic and invocation mode. Respect signed zero, non-finite values, mixed widths, coercion and user replacement. |
| Private iteration | Avoid building a cursor object when the only user is a checked iteration step on a supported container. | Re-read the live view after possible mutations. Preserve holes and cursor progress on fallback. |
| Scalar constants and copies | Emit stores directly when a slot is known to hold no reference. Avoid adding unused scalar constants to the image. Carry available tags through copies and moves. | Prove the old destination is plain before skipping a release. Retain the ownership path on uncertain overwrites. |
| Comparisons | Share integer and floating-point guards and one result write. Skip impossible pairs, use tags for nullish equality, and use the boolean already produced by the service. | Loose comparison still groups empty tags. Conversions, ordering, hooks and unsupported pairs use the service. |
| Text and fields | Short ASCII constants keep their full word and name hints without a retain. Equal-tag inline strings can compare their payloads. Only registered length properties need the length-cache fallback in loops. | Preserve string mode and length. Fallback handles other representations. A receiver must still pass the cache checks. |
| Numeric facts | Infer a boolean for strict equality, use numeric truth rules for proven doubles and admit proven numeric increments to typed loop analysis. | Handle both signs of zero and NaN according to language rules. Preserve overflow exits and coercion. Length hooks can return non-numeric values. |
| Function entry | Install uniform rules once before dispatch, including on resume. Remove status checks on valid register copy, clear and load operations. | Keep per-instruction rules for mixed bodies. Keep the calls and their release effects. Other services retain error and suspension paths. |
| Object and list construction | Inspect keys in place when resolving literal shapes. Reserve space once for a known range of register values. | Preserve key order, repeated-key behavior, removal rules, independent object identities and fallible allocation. |
| Bound floating-point records | Distinguish shared-prefix field lists by pointer **and length** and check for collisions under host spelling. Share the spelling check across hosted JS and compiled bindings. | Include the host view. If names collide, let the general record path perform ordinary replacement. |
| Initializers | Delay guard construction until a fast path will be emitted. Encode consecutive cold constant loads as ordered pool indices consumed by a shared local loop. | Stay inside the same block, rules and handler state. Invoke the existing service once per destination in order. Never share constructed objects or lists between executions. |
| Resumption | Replace a linear chain of continuation comparisons with a switch for multiple sites. Ordinary entry takes the default edge. | Interleave normal and exceptional continuations. Preserve the default for unknown IDs and sites without an exceptional entry. |
| Mixed comparisons | Let a typed double loop compare against an unknown bound that is actually an integer. Keep the converted value local to that operation. | Sign-extend 32-bit integers. Check wider values for exact representation in the range from −2⁵³ to 2⁵³. Leave other cases to the general comparison. |
| Field values | Preserve both halves of a scalar word on a field or array transfer, including the name hint of a short string. Borrow an own-field receiver during lookup. | Keep type, shape, reference and prototype guards. The result owns its value independently before the destination is replaced. |
| Inference and collection | Account for arbitrary concatenation and length hooks. Trace guarded edges to a fixed point in the compact collector. | Retain conservative facts across object hooks. Reach a guarded value only when both the holder and guard are live. |

The [native Vec3 example](vecmath.mjs) exercises the actual registered module. The V4 and V11 runtimes produced `[512,640,768,1,true]`. Passing the module's name or supplying its exported signature gave identical unoptimized LLVM text. That establishes binding compatibility. It gives no evidence that the game’s mutable Ember globals can be treated as those bindings.

## Next work in priority order

1. **Keep mixed loops on their fast paths.** Use the [per-instruction exit counts](validation.md#v60-indexed-properties-method-fields-and-loop-exits) to distinguish failed index conversion from a valid object result. Test an indexed getter, a hole, coercion and a typed view resized by a callback. Check the original loop counters as well as overall production time.
2. **Reduce transfers into short calls.** Count which copies retain an incoming owner, release an old owner or do both. The most frequent targets in the diagnostic scene are minimum, maximum and rounding. Check the actual callable after all observable argument evaluation. A method needs the correct receiver and a separate identity test. Confirm which transfers disappear in the optimized object.
3. **Check the large-function cutoff against time.** Compare focused control-flow cleanup with the existing pipeline. Include compile time, generated code size and matched replay timing. A large initializer and a hot loop have different performance implications.
4. **Preserve layout information around real mutations.** Trace the building records used by supply and stock checks. Validate deletion, reinsertion, prototype changes, setters, multiple layouts and descriptor presence. Leave holes and observable mutations visible to ordinary lookups.
5. **Validate the engine boundary separately.** The binding microbenchmarks already cover real native record inputs and returned records. An engine-level result needs the exact registered adapter, receiver, argument retention and destination behavior. Profile an actual renderer with equivalent input and a silent audio session before stating any FPS result.

## Evidence and reproduction

* [Integration and validation](validation.md) describes the source revisions, exact input hashes, commands and execution criteria.
* [Type propagation](types.md) traces numeric loops, typed arrays, field reads and source-level opportunities.
* [Bindings and records](bindings.md) follows the game adapters, module registration, layouts and fallback requirements.
* [LLVM backend](backend.md) independently audits the IR, size thresholds, status checks, ABI risks and large data.
* [IR inspector](inspect_ir.py), [native service counters](profile_services.py), [semantic probe](probe.js), [large probe generator](make-probe.mjs) and [full-state checker](check-state.mjs) support repeatable reviews.
