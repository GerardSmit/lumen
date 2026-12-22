# Let's Settle This · native bindings and vector-like objects

This is the binding review's working record. It describes the builds made during the review, not the current code. See [the combined decision and performance results](README.md) for what survived validation, and [the integration log](validation.md) for how it was measured. For the host side, start with [three kinds of values](#three-distinct-kinds-of-values) and [the independent native regression](#focused-regression-checks). For the game, start with [ordinary coordinate objects](#v2-simulation-and-scene--measured-coordinates-and-their-consumers).

## Native records measured with two runtime archives

The game uses ordinary coordinate objects. The [binding benchmark](vecmath-cost.mjs) exercises the actual registered `vecmath` module in isolation. It links one speed-optimized guest object to two runtime archives. The benchmark warms each shape for 1,000 calls, checks numeric results, object identity and all 150,000 getter invocations, then prints elapsed milliseconds. The driver discards one complete run per side and alternates the order over six more paired rounds. See [measurements, object hashes and state checks](results/v27-profiles.json).

| 150,000 calls | V26 median ms | V27 median ms | V26 / V27 |
| --- | ---: | ---: | ---: |
| `dot` with ordered fields | 13 | 13 | 1.00× |
| `dot` with reversed fields | 13.5 | 12 | 1.13× |
| `dot` with inherited `z` | 287.5 | 49 | 5.87× |
| `dot` with a getter for `y` | 302.5 | 62.5 | 4.84× |
| `add` returning a new vector | 31.5 | 30.5 | 1.03× |

The large change is in the property lookup that follows a failed direct projection. The runtime keeps a bounded, per-context mapping from each binding field's full static spelling to its module constant index, including the absence of a match. It never keeps the property value. Getter calls, inheritance and replacements continue to execute. The fast path for ordinary records also avoids a repeated table borrow when no field roles are enabled. The one-millisecond changes are close to the clock resolution and carry little evidence of a separate gain.

The native registration test passed. Both module-selection modes emitted the same LLVM text and the independent program printed `[512,640,768,1,true]`. The selected VM suite passed 300 tests. Linking the V26 village and scene objects with the V27 native runtime also reproduced both entire Node state lines. This checks compatibility and isolates the archive change. The speedup for inherited properties is specific to calls across this native adapter.

A second [six-round comparison](results/v34-profiles.json) used the same guest object in both columns. The later implementation keeps up to three owned arguments in a local array and exposes the already ordered slice to a descriptor only when all parameters are required, positional and present. It still uses the general binder for keywords, optional arguments and arity errors. The test verifies both input and output contracts, including the getter count.

| 150,000 calls | V33 median ms | V34 median ms |
| --- | ---: | ---: |
| `dot` with ordered fields | 11 | 10 |
| `dot` with reversed fields | 11 | 10 |
| `dot` with inherited `z` | 43 | 40 |
| `dot` with a getter for `y` | 55 | 51.5 |
| `add` returning a new vector | 27.5 | 24 |

The V34 registration test, both module selections and both game-state comparisons passed. The filtered VM run passed 314 tests with 160 filtered out. Compare columns within each run. Host load, compiler code and guest objects changed between the two experiments.

By V26 the village created 31,709 numeric coordinate pairs. This is down from 745,434 at V24. The 713,725 avoided allocations match the counted specialized calls to `canWalk`. See [how the caller proved the argument did not escape](validation.md#v26-measured-allocation-removal).

## What to optimize first

**For the measured simulation, prioritize the fixed slots of ordinary JavaScript objects.** V2 recorded 746,180 numeric `{x, y}` constructions in the simulation and 4,143,697 in the scene. None of those pairs came back with fixed slots. Changing the transition limit at the shared layout root and relinking the identical V2 village object put all 746,180 numeric pairs in fixed slots. The median timed total fell from 3,112 to 2,836 ms in the [same five-round series](validation.md#reproducing-the-reported-slowdown). A fixed slot still belongs to an allocated object.

**For the scene, prioritize repeated lookups of mutable native methods.** Four `Math.imul` sites in `hash` accounted for 56,007,228 calls to the `GetCalled` service in V2. By V7 the diagnostic counted 14,001,755 successful calls to the numeric version of `hash` and 52 ordinary entries. An own property belongs to one receiver. Two objects with identical layouts can store different functions. A safe cache must reload the current slot or verify both the receiver's identity and the absence of intervening mutations.

**For Studio code size, the initializer deserves separate attention.** In the Isolated build one function accounts for 92.5% of static load-service sites. The later lowering defers guards that this cold initializer discards. For allocation elimination, `rotate` and its immediate consumers offer a small proof case shared by all three bundles.

The strongest candidate for a native result consumed immediately is `core.inputMouseWheel().y`. The current Studio entry uses a mutable global and an Ember-specific conversion wrapper. Recognizing the spelling `Vec2`, `Vector`, `x` or `y` cannot establish the callee, data layout or conversion rules. Both headless bundles skip this operation altogether.

## Scope and evidence

The source review used Lumen at `16c2687e` with local edits, the game at `ff35fb12`, its `engine` checkout at `491e3262`, and the engine's own Lumen submodule at `8abe864b`. Lumen links below are relative to this repository. Game paths start at the sibling `letssettlethis` checkout. Generated binding paths start at `engine/crates/ember-js/src/` inside that checkout. The engine sources establish the expected host contract. They do not establish that the current standalone object links that host.

The project's `LetsSettleThis.emproj` selects `.ember/village.js`. The local `tools/lumen-bench.mjs` instead emits two executable workloads in `.ember/perf/`. Its scene branch replaces the renderer and engine with a counter and a fixed-size screen. Those runs can check JavaScript results and call counts. They cannot establish native argument fidelity, engine behavior or binding speed.

| JavaScript input | Bytes | SHA-256 prefix | Calls to project / unproject | Calls to projectGround / unprojectGround | Studio wrappers |
| --- | ---: | --- | ---: | ---: | --- |
| `.ember/village.js` | 3,832,969 | `f99f19be589c5cd5` | 36 / 10 | 40 / 9 | Present |
| `.ember/perf/village.js` | 161,683 | `7c7dceff6c1d7c95` | 6 / 1 | 12 / 6 | Absent |
| `.ember/perf/scene.js` | 3,813,443 | `cedf646d9307beae` | 36 / 10 | 40 / 9 | Absent |

These are static text counts. For each of the four identifiers, count word-boundary matches immediately followed by `(` and subtract its one function declaration. A pair of calls on one line counts twice. These counts establish source coverage only. They do not estimate dynamic frequency. The Studio bundle reads `ember` at line 9098, registers `onFrame` at 9099, creates the setter adapters at 9117–9119 and reads input at 9217–9218.

## Controlled simulation comparison

The [integration review](validation.md) describes the source snapshots and inputs. **Before** is the baseline with the pre-existing local changes. **Isolated** is the first candidate isolated from concurrent work. **V2** is a subsequent candidate with runtime counters collected separately. **Head** is useful for tracing initial issues only. Static counts here use `--llvm-opt none`. The first two reports are `before/village.none.json` and `isolated/village.none.json` under `target/lst-llvm/`. Their embedded LLVM SHA-256 prefixes are `983945afbe59a75c` and `bb480f0b7e463600`.

| Static measure | Before | Isolated | Change |
| --- | ---: | ---: | ---: |
| LLVM text bytes | 118,523,380 | 98,167,383 | −17.17% |
| Conditional branches | 191,699 | 150,919 | −21.27% |
| Direct runtime service sites | 49,747 | 47,155 | −5.21% |
| Load / test / clear | 6,956 / 2,252 / 18,922 | 5,727 / 1,274 / 18,634 | −1,229 / −978 / −288 |
| Get / set field | 3,574 / 476 | 3,580 / 476 | +6 / 0 |
| Objects / lists | 445 / 507 | 445 / 507 | 0 / 0 |
| Two-field objects / candidate `x, y` pairs | 177 / 82 | 177 / 82 | 0 / 0 |

All 599 registered function indices have matching names and unchanged counts of object and list construction sites. The six additional field-service sites are in anonymous functions 109, 127 and 130, `observe` (256) and `advanceUnits` (477, two extra). These are code-generation counts. A guard may keep a service off the executed path.

For `rotate` (134), load sites fall from 11 to 9 and test sites from 3 to 0. Its four alternative object constructors remain. `project` (135) and `unproject` (136) still have six and four field reads respectively, each with a fresh result. `between` (492) still has six field reads and one object site. The candidate reduces static control flow and constant handling. It has not removed the temporary point at this call boundary. Changes to the runtime's implementation of a constructor can still lower the cost of each use.

## V2 simulation and scene · measured coordinates and their consumers

The later `v2/village.none.json` identifies 97,218,412 bytes of LLVM text by SHA-256 prefix `8bcfa1b749044398`. It still has 445 object sites, 177 two-field sites and 82 candidate `x, y` sites. The scene report identifies its IR by prefix `255e40b4fba9bde3`. The following counts come from `counts.json` and `sites.json` in `v2/village-counters/` and `v2/scene-counters/`. They cover instrumented headless runs, including initialization and warm-up. Inline operations that bypass these services are invisible to the counters.

| What the wrapper saw | Simulation | Scene |
| --- | ---: | ---: |
| Calls to `new` with kind `OBJECT` | 857,127 | 4,397,469 |
| Two fields / two numeric fields | 771,704 / 748,311 | 4,169,649 / 4,146,228 |
| Ordered short keys `x, y` / both values numeric | 746,180 / 746,180 | 4,143,697 / 4,143,697 |
| Nonempty objects returned with slots | 103,589 | 140,324 |
| Numeric `x, y` pairs returned with slots | **0** | **0** |
| Calls to `get_field` for `x` / `y` | 1,515,495 / 1,514,597 | 11,679,522 / 10,350,435 |
| Of those, returned a regular slot for `x` / `y` | 719 / 630 | 5,951 / 5,141 |
| Calls to `get_field` for `world` / `tiles` | 1,491,455 / 1,924,432 | 1,498,926 / 2,741,829 |

The `counters.c` constructor wrapper checks object kind, width, the one-byte inline keys in order and numeric tags 4–7 before dispatch. These pairs represent 87.06% of simulation and 94.23% of scene object calls. After success, `has_slots` requires a reference, a nonzero even view, a nonzero even shape and a slot pointer. The wrapper increments `records[7]` for a numeric pair with slots. Its reporting function omits zero counts, so the absent `numeric_xy_with_slots` key means zero here.

The field wrapper counts a regular slot after success only when the caller supplied scratch space, the returned shape is nonzero and the slot differs from `LENGTH_SLOT`. In the simulation 1,521,963 of 9,151,270 successful service reads reported such a slot. Of 3,702,212 returns tagged `num` or `int`, 46,292 did so. Other objects also have fields named `x` and `y`, and cold callers can supply no scratch space. These figures cannot be interpreted as cache hit rates.

### A specific source path worth measuring

In `target/lst-llvm/village.js:1704–1713`, a grid rebuild runs the nested loop over `SIZE = 65 × 4`. Its default terrain predicate returns true (line 1189). Each accepted cell evaluates `canWalk(s.world, { x, y })` and then consults `s.world.tiles[...]`. On an in-bounds point, `canWalk` calls `inside` and `tileIndex` (lines 742–755). Both read both components. The same operations appear in the game at `src/simulation/pathfinding/grid.ts:30–34` and `src/world/world.ts:42–60`.

| V2 body | Evidence in `v2/village.none.ll` |
| --- | --- |
| 275 · `grid` | Loads of constants 334 and 336 at 975003 and 975057 precede `new(19, 20, 2, 4)` at 975092. A second static copy occurs at 1012819, 1012885 and 1012932. |
| 166 · `inside` | `x` then `y` at 405896 and 406035, both with a nonzero scratch argument of 32. |
| 165 · `tileIndex` | `y` then `x` at 405088 and 405449, scratch argument 24. The first site compares the receiver's current nonzero shape with `lumen_state_210_802` and checks slot storage, value and destination tags before its inline copy. |
| 169 · `canWalk` and 275 · `grid` | `tiles` at 410942, then in the caller `world` and `tiles` at 975846 and 975937. These are separate accesses with intervening calls. |

The per-site simulation report records **743,600 executions** of `grid`'s constructor at native offset 48,399, equal to eleven full 260 × 260 passes. This count is 99.65% of the total numeric pair count. Three field accesses at offsets 48,099, 49,800 and 49,977 each ran 743,600 times, as did `canWalk`'s field service at 1,136. Each field service in `inside` ran 745,181 times and each in `tileIndex` ran 746,827 times. Those functions also serve other callers. The scene likewise records 743,600 calls at the grid constructor, plus 997,042 constructor calls at `rotate` offset 2,310 and 937,166 at `unproject` offset 3,561. The per-site report records return addresses and services. The argument classification is aggregated separately.

### Why a point may miss its shape

The Isolated snapshot and V2 use the same [literal construction path](../../crates/lumen-vm/src/managed/dynamic/table/access.rs). `t_new_shaped` borrows keys and tries the last layout cached on the first name, checking kind, width and **every key in order**. A miss follows the individual name transitions. The [shape implementation](../../crates/lumen-vm/src/managed/dynamic/table.rs) in the measured baseline permits 32 fields per grown shape and 32 outgoing transitions per shape, including the empty root shared by objects. The two limits are independent. If the root cannot admit a new first key, a two-field literal can lose fixed slots even when both names are program constants. The [constructor service](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) then creates a table and inserts its fields individually. Growing that table faces the same root limit.

Before `shape(0)` constructs a point at lines 715 and 725, the bundle initializes records beginning with 22 distinct candidate names, including `kind`, `role`, `lumber`, `fisher`, `name`, `plank`, `sheet`, `log`, `fish`, `ammo`, `coal`, `sword`, `scythe`, `Village`, `land`, `smallTower`, `hall`, `barracks`, `smallHouse`, `housing`, `width` and `axe`. The `cycle` input tables at lines 57–58 contribute eight further candidates through the first goods `grain`, `flour`, `water`, `wine`, `sheep`, `stone`, `bread` and `meat`. The first entries of `jobs` and `mineOre` at lines 681–682 add `well` and `coalMine`. The prelude also constructs a `constructor`-first object at LLVM line 9732. This gives a concrete reason to test root capacity. Computed keys must keep a valid [module name hint](../../crates/lumen-vm/src/managed/dynamic.rs) to participate, so these source candidates do not prove which transitions actually succeeded.

1. **The working tree raises the empty root's limit to 128.** Width and deeper branching remain limited to 32. Existing transitions are reusable even at capacity. The program retains each admitted shape because compiled caches use its address. Evicting a shape and reusing its address could silently select a different slot. Measure extra retained memory and failed linear searches. Preserve the fallback for capacity, nonconstant keys, duplicate names, removal-on-nil rules and unsupported kinds.
2. **Check the effect at construction and at consumption.** Compare `numeric_xy_with_slots` and the per-name field counts against V2. Separate missing name hints from root and deeper capacity failures if pairs still lack slots. A successful fix should retain fresh object identity and substantially reduce the number of `x` and `y` field services. Confirm identical state against the independent Node output. Recheck a workload with many unrelated first keys, reversed field order, mutation through an alias, deletion, a getter replacing a data property, and a field added after the cap.
3. **Measure the interaction with reference-valued cached reads.** `blankWorld` constructs `seed, revision, tiles` at 404646. `createState` initializes 18 properties with `define`, including `world` at 660266. The baseline reports 3,714,123 reference results into plain destinations, but only 121,977 of those returns report an ordinary slot. The next measurement must establish how many have a reusable slot once root pressure is relieved.

The working tree after V2 implements the third change through [`read_slot`](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs). For [cached own-field reads](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs), the caller checks the current nonzero shape and live slot storage. A hole still takes the service path. Two uncounted words allow an inline copy. If either operand needs ownership work, the shared helper loads the complete source word, [retains it](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) before releasing the old destination, and then stores it without touching the old receiver again. A declared scalar slot still requires its specified tag. Test a child surviving its parent, a self-reference, destination overlap and a getter mutating the next receiver. In particular, `canWalk` can run code between the two reads of `s.world`. Do not hoist the second across the call without a separate effect proof.

### V4 candidate · resolve a literal's layout before allocating slots

The earlier [constructor](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) reserved space for all values before it knew whether the object could use a shape. While testing the last layout cached on the first name, it cloned each value as its key matched. A later key mismatch discarded that prefix and restarted construction. For example, alternating `{u: child, v: 1}` and `{u: child, w: 2}` could acquire and release an unnecessary owner of `child` on each change of layout.

The V4 candidate resolves the complete ordered layout first. A validated [module hint](../../crates/lumen-vm/src/managed/dynamic.rs) establishes the first key. Only layouts built from that key are stored on its hint. A repeated pair therefore needs one more key comparison after checking kind and width. A debug assertion checks the first-key invariant. When the language removes a field on nil, the resolver also inspects the values without taking ownership. Duplicate keys, unsupported kinds, excessive width and unrecognized layouts can fall back before a speculative slot reservation.

[`Fixed::filled`](../../crates/lumen-vm/src/managed/dynamic/table.rs) checks the source width, makes one fallible reservation and consumes the values in order. The same initializer serves [fresh layout instances](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) and [named floating-point binding results](../../crates/lumen-vm/src/managed/dynamic/bind.rs). Register values are cloned only for slots actually being populated. The completed table follows [the existing managed allocation path](../../crates/lumen-vm/src/managed/dynamic.rs), including the heap limit, collection poll and normal release.

This saves speculative allocation on failed layouts and repeated ownership work on mismatched prefixes. A successful two-field record still has a fresh managed object, a boxed table and an independent vector of slots. Repeated numeric pairs mainly benefit from less checking and a single fill path. Reusing an existing object's storage would require stronger lifetime evidence. Inline storage would also require reviewing the lifetime of every compiled slot pointer after growth and dictionary conversion. Attribute any measured changes to the complete candidate unless the constructor is isolated in a separate comparison.

### Does this call a known native vector operation?

The V2 compile log lists `aot-bigint`, `aot-buffer`, `aot-json` and `aot-regex`. It omits `aot-bind`. The 4,431,138 calls to the native dispatch service include ordinary built-ins. The [dispatch logic](../../crates/lumen-vm/src/managed/dynamic/call.rs) supports built-in native methods, and the point constructor above is the generic JS object service. Neither the numeric tags nor this service count identifies a registered vector binding. A direct native vector ABI cannot optimize this path. Shared object layouts and guarded field reads apply regardless of the producer.

### V3 evidence and the optional two-slot experiment

The V3 `village-counters/counts.json` reports 860,220 calls to `new`, 857,127 for objects. **All 746,180 numeric coordinate pairs now had direct slots.** The busiest constructor in `sites.json`, `grid` at offset 48,196, ran 743,600 times. A versioned comparison should separate the effect of making slots available from the cost of allocating them. These service counts cannot identify allocator time.

The current first-name hint already handles a repeatedly used literal in one context. A second table indexed by instruction position would still need to validate computed keys, nil removal and ordering. The [binding cache](../../crates/lumen-vm/src/managed/dynamic/bind.rs) already includes the full static field slice and host view. A dedicated site cache looks worthwhile only if measurements show repeated eviction by competing layouts.

The isolated `v7/small.diff` candidate stores up to two initialized `Value` slots inside `Fixed`. Its intent is to save one vector allocation. It retains the table box, the managed handle and ordinary shape identity. The review found no unrefreshed address on a successful growth or copy path. Placement republishes the boxed address, a spill reserves before moving owners, and conversion to a dictionary preserves insertion order. The review also exposed a separate allocation failure in the binding writer, addressed by the V10 candidate below.

The example [bound Vec3](../../examples/console-gc/src/vecmath.rs) has three `f64` fields. The pair experiment still allocates its slots. Testing three inline slots would also increase the size of tables used for unrelated values. Compare peak live memory, allocation count and elapsed time on both pair-heavy and three-field workloads. The hosted [packed record representation](../../crates/lumen-vm/src/table/entry_vec.rs) uses a separate trailing region of raw numeric words. A compiled mutable field can later own a reference and must remain visible to the managed tracer.

**A narrower route to eliminating a record.** For an immediately consumed fresh literal, prove unique constant keys, exact numeric source words and no other uses of the object across control flow or exception handlers. Substitute its input registers for the corresponding [projected field arguments](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/inputs.rs) only when every consumer is guarded and effect-free. On a miss, create the ordinary object once from the already evaluated values. Account for observable allocation limits and collection hooks. A bound result also requires the exact registered entry and an explicit unboxed record-return contract. The existing [scalar entry](../../crates/lumen-bind/src/desc.rs) covers scalar parameters and results.

The hot grid is a harder case. `canWalk(world, p)` evaluates `inside(p) && walkable(world.tiles[tileIndex(p)])`. A getter for `world.tiles` can replace `tileIndex` after the first use of the point. Guarding only the outer function or checking both callees before a potentially effectful read would be unsound. A viable specialization must prove that this intervening read is an ordinary own-data access, or materialize the point before the effect and continue at the correct instruction without replaying it. Preserve short-circuit evaluation. Current projection is confined to the outermost numeric call.

## Scene design review · which allocations can disappear

The following instruction positions refer to the scene compiled in `target/lst-llvm/v3/scene.obj.log`. They differ from the village IDs. `target/lst-llvm/scene.js` supplies the source, and `v3/scene-counters/{counts,sites}.json` supply the earlier service counts. An offset in the service report identifies a compiled call site. A PC below identifies an instruction in the logged function. Counts exclude inlined operations and cannot measure the current candidate's speed.

The scene made 4,571,395 calls to `new`, including 4,397,469 objects and 4,143,697 numeric coordinate pairs. Every one of those pairs already had direct slots in V3. **Start allocation elimination with a fresh result that is immediately unpacked.** One site returning a pair from `rotate` ran 997,042 times. The point passed into the grid predicate ran 743,600 times and requires a stronger proof across calls.

### The grid's actual call order

| Scene function and log line | Operations relevant to a shortcut | V3 evidence |
| --- | --- | --- |
| `grid` #277, 151841 | PC 50 calls the terrain predicate. PC 52 can skip the entire point. PCs 53 and 55 select the closure and read `s.world`. PCs 56–60 build the object, PCs 61–65 copy the arguments, and PC 66 calls the selected function. | `new` at +48196 ran 743,600 times. A later `world` read at PC 74 follows another call and a store. |
| `canWalk` #170, 145572 | PC 5 calls the first child. PC 7 can skip the remainder. PC 8 selects the last child before `world.tiles` at PC 10. PC 11 selects the index function. PCs 16, 18 and 22 compute the index, read the element and invoke the previously selected child. | One `get_field` service call, but 743,599 `clear` calls. A successful field cache leaves ownership work. |
| `inside` #167, 145496 | PCs 0–1 check destructuring. PCs 2 and 4 load both coordinates before either `Number.isInteger` lookup. Calls at 11 and 19 short-circuit. PCs 28 and 31 read the captured limit. | Eleven `get_field` services per coordinate and one `get_called` per predicate site. |
| `tileIndex` #166, 145488 | PCs 0–4 read the second coordinate, read a captured multiplier, multiply, read the first coordinate and add. | 1,389 `get_field` services at each of its two sites. |
| `walkable` #169, 145556 | PC 0 negates the cell's truth value. PCs 2, 6 and 10 each read `kind` before a strict comparison. | 1,001,070 `test` calls at +67. The three field sites made 89,433, 89,409 and 89,393 service calls. |

These are whole-function counts. Other callers reach the same helpers. In particular, assigning every `walkable` test to the grid would overcount it.

### What the current compiler covers

* [Input analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/inputs.rs) groups same-argument field reads by spelling and language rules. The [caller](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) validates the actual reference, live slot and numeric tag. A projected record can now pass the `BranchNil` destructuring check. The checked reference cannot be nil or null. Treating a general truth conversion as equally safe would skip possible language hooks.
* The [numeric analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) can forward scalar captures of a checked child. [Native lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/native.rs) supports `IsInteger` for guarded numeric inputs. The current declaration, closure and mutable native-member guards all still apply. The scalar environment mechanism does not forward arbitrary record arguments or turn `world.tiles` into a numeric projection. The current `New` still requests an ordinary managed object.
* The current [truth path](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs) handles scalar tags directly. It also permits a shaped table or typed view after checking the reference and even view when the module has no truth hook, boxed-value name or false-empty-table policy. The [runtime](../../crates/lumen-vm/src/managed/dynamic/arith.rs) still handles uncertain references. The scene had 858,221 null tests across all sites in V3, so the count at +67 is only an upper bound on the opportunity left after the scalar change.

### First allocation target · return the fields to a proven consumer

The scene has three different functions named `rotate`. The measured site belongs to **unit 134**, symbol `lumen_local_135266438`, offset +2350. The source at lines 19–38 and log at 144334–144435 show four return paths. Each constructs a fresh ordinary object at PC 12, 19, 26 or 33, copies it once and returns it. The consumers immediately test for null and extract both fields. In `project` #135 this is PCs 14–20, and in `unproject` #136 it is PCs 12–18. Both leave the first component in register 3 and the second in register 6. Their own later result objects have independent uses. For example, `unprojectGround` mutates its result. Leave those objects intact.

1. Infer a small ordered list of unique constant field names and scalar kinds from **all** reachable returns. Require an ordinary data literal, no spread, conversion hook, hidden key, alias escape, mutation or other use. Only the key constants feeding the proven constructor may disappear. Preserve the existing conversion, bitwise, comparison and negation rules, including signed zero and NaN.
2. Verify the evaluated closure, receiver convention, arity and numeric input tags at the actual call PC. In both consumers the callee is selected before reading the input properties. Those reads may run getters. Retain the selected closure and evaluate the arguments once before trying the numeric entry.
3. Use a private result containing status and the scalar components. [LLVM aggregate lowering](../../crates/lumen-llvm/src/lower.rs) supports several local results. Keep the public managed call convention unchanged. Extend the existing numeric return analysis, which currently accepts a single tagged kind. Require a single-entry consumer with only copies, a non-null check and ordinary field reads. [Register liveness](../../crates/lumen-vm/src/ir/live.rs) must prove every alias dead on every exit. Respect destination releases, exception handlers, debugger-visible locals and alternate entries.
4. On success write the scalar destinations in their original order. On a failed guard or a pure arithmetic bailout run the ordinary call and unpack sequence once, using already evaluated arguments. Never replay a getter or host call. Retain ordinary allocation where tracing, collection, finalizers or an enforced allocation budget can observe its removal. The ABI's call-stack budget measures nested calls, so it cannot certify heap availability. An actual allocation failure remains terminal.

### Second allocation target · pass a fresh literal into a checked consumer

For `grid`, follow the original result from register 19 through registers 18 and 36 to the point argument. The precomputed scalar sources are registers 21 and 23. Require a single-entry path with no other users of any alias. Map each forwarded parameter to its projected fields in each child by **name and rules**, since the children read them in opposite orders. Check the actual child closures, their individual captured values and any transitive native dependency. Equal source spellings do not prove equal environments.

An initial implementation can accept only a completely guarded, effect-free region. At the point where `world.tiles` is needed, require a present own-data slot. A direct element read needs an eligible dense view, a valid in-bounds index and a live, non-hole element. Require safe truth and plain data reads for the final predicate. Strict text equality must compare contents when equal strings can have distinct addresses. A miss before any effect can construct the literal once and call the original selected function. Keep the original calls whenever any of those proofs is missing.

A more general continuation can materialize the point once immediately before an effect, then resume with the already selected callee and live operands. For example, a getter for `world.tiles` can replace both following functions. The current call must use the **old** final predicate selected at PC 8 and the **new** index function loaded at PC 11. The latter can retain or mutate its point argument. A later getter on an array element can alter a field of the returned cell. Replaying a prefix after either getter would change behavior.

### A smaller field-cache experiment

Across the scene, 505,397 of 544,212 `kind` service calls reported an ordinary slot. The three `walkable` sites alone accounted for 268,235 field services. This supports checking for alternating layouts. It does not show how many layouts each site saw. First count distinct successful shapes and adjacent transitions per original instruction. If two layouts dominate, keep the previous successful shape and one-based slot on a distinct successful fill. Probe it only after the primary shape misses.

The [per-context method record](../../crates/lumen-vm/src/aot_abi/dynamic.rs) has unused prototype and receiver-mode words at dedicated ordinary field sites. A marked secondary slot in those words could preserve record size. Require an explicit marker disjoint from receiver flags, nonzero aligned shapes, an in-range ordinary slot and the current receiver's storage or write permission. Keep the hole check. Clear the alternate on an unsupported result and never interpret a length, role, prototype or native-method record as a second field. Old records must fail the marker test. Even a warm cache must perform each lookup when a getter can run.

Test changed receiver layouts, inherited data, a getter replacing either child, an index function retaining its argument, a false first predicate, a missing list element, captured limits changing between calls, null destructuring, and heap exhaustion. Compare the complete output and construction counts separately. These proposals carry no measured speedup.

## Mutable native methods · implemented after V2

The `GetCalled` operation reads a function that will be called. It is separate from dispatching the call. In V2 the [service](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) checked the existing method record, then returned an ordinary own field immediately without populating that record. Every iteration could repeat the lookup.

| V2 counter | Simulation | Scene |
| --- | ---: | ---: |
| `GetCalled` | 3,977,755 | 110,967,372 |
| With reference receivers | 3,977,719 | 109,324,675 |
| Requested spelling `imul` | 133,652 | 56,140,880 |
| Requested spelling `floor` | 28,800 | 15,837,326 |
| Requested spelling `isInteger` | 1,597,168 | 1,676,841 |
| `CallNative` | 4,431,138 | 111,119,724 |

The method counters classify the requested spelling before lookup. For stronger attribution, `target/lst-llvm/scene.js:4915–4919` computes a hash with four calls to `Math.imul`. Scene function 560 (`lumen_local_135266864`) reads global constant 100 (`Math`) four times. Its calls to `GetCalled` for constant 11885 (`imul`) at LLVM lines 3026718, 3027268, 3027800 and 3028316 use sites 1145–1148. Native offsets 501, 1571, 2529 and 3595 each recorded 14,001,807 executions. Together those sites account for 99.76% of `imul` lookups and 50.47% of all scene `GetCalled` executions. In the simulation, `inside` reads `Number.isInteger` at LLVM lines 406306 and 406860. Native offsets 1011 and 2014 each recorded 745,181 executions.

### Why the existing caches need a separate guard

The [JS library](../../crates/lumen-js/src/ir/library.rs) builds a namespace for `Math` and a callable object for `Number`. The [image loader](../../crates/lumen-vm/src/managed/dynamic/image.rs) inserts the members using the text of each path's last component. These keys can lack module name hints. The JS declaration lists 35 native entries and eight numbers for `Math`. The [compiler](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/program.rs) filters unreferenced names before image creation, so the declared width alone cannot establish that the namespace exceeded the 32-field limit. Increasing the shared root's capacity cannot restore a missing module hint.

The existing prototype cache can share an inherited function across receivers when their shape, prototype and watched dependencies agree. Such receivers can have different functions in an own data field. The new [lookup](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) caches a native word only after a plain own read with zero prototype hops. It excludes field-role dispatch, weak and scope tables, custom key handling, opaque and nonordinary receivers. It never uses the spelling of a built-in or a game symbol to select a fast path.

### Ownership, invalidation and compatibility

* The 64-bit [direct view](../../crates/lumen-vm/src/aot_abi/dynamic.rs) uses four bytes at offset 28 for a nonzero token identifying one version of one receiver. Its shape stays at offset 32 and its size stays 72 bytes. The counter belongs to the open module. It cannot wrap. After exhaustion a new version uses normal lookup. A reclaimed object's address is never sufficient for a hit.
* The [method record](../../crates/lumen-vm/src/managed/dynamic.rs) stores the same token in `Method.spare` and the complete uncounted native word. Its owner is nil and its ordinary slot and receiver-passing markers are zero. The cache cannot prolong the receiver's life. Existing prototype and role-field records retain their own guards.
* Marking a receiver as watched closes in-place stores that could otherwise skip invalidation. The [table view](../../crates/lumen-vm/src/managed/dynamic/table.rs) clears the token when refreshed, including after replacement, growth, deletion and accessor installation. Another read can assign a fresh token. All sites on the old version then miss.
* The [compiled lookup](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) first checks the method record exists. Only `GetCalled` with a nonzero `spare` takes the token branch. Older runtimes initialize `spare` to zero, so the former padding in their views is never required. A mismatch goes to the service. On 32-bit targets the layout and lookup remain unchanged.

Reading the function must still happen before evaluating the arguments. If an argument changes the property, the already selected function runs for that call and the next lookup observes the new property. Preserve ordinary receiver passing, conversion, throws and side effects. Keep the existing dispatch path. A reduction in `GetCalled` does not predict an equal reduction in `CallNative`.

The [compiled binding host](../../crates/lumen-vm/src/managed/dynamic/bind.rs) also puts native words in mutable module objects. When a registered module uses this same call operation, the guard can reuse the complete word, including its program-local `BOUND_NATIVE` index. The subsequent invocation still goes through the descriptor and view selected at registration. This cache introduces no dependency on `lumen-bind`, and does not infer a record type, eliminate a host conversion or embed a process address.

## V5 candidate · reading a captured variable in one step

The [JS frontend](../../crates/lumen-js/src/ir/function.rs) often reads a captured variable in two steps. `GetCapture` copies the cell reference to a temporary. `GetCell` immediately replaces that reference with its contents. A later `CheckSet` reports an uninitialized binding using its source name. This sequence also appears in small functions that process the simulation's points.

| V2 service counter | Simulation | Scene |
| --- | ---: | ---: |
| `get_cell` | 4,555,064 | 9,321,546 |
| `get_upvalue` | 0 | 0 |
| `get_upvalue_cell` | 0 | 0 |

Both capture services were instrumented. Zero service calls can coexist with many direct capture reads. Match `target/lst-llvm/v2/village-counters/sites.json` against `village.none.ll` to distinguish the patterns. The line pairs below give the first and second fallback calls in that file.

| Simulation function | Native offsets | LLVM lines | V2 `get_cell` calls | Candidate applies |
| --- | --- | --- | ---: | --- |
| `visit` #177 | 631, 944, 1904 | 448011/448126, 449324/449439, 449684/449763 | 1,013,875 | All three sites read and overwrite the same temporary |
| `random` #189 | 1154, 1488, 2120 | 526847/526962, 527368/527483, 527639/527754 | 400,956 | All three sites read and overwrite the same temporary |
| `grid` #275 | 45268 | 1011603 | 743,600 | A local cell in register 5 survives the read into register 9 |

The first six sites accounted for 31.1% of the simulation's V2 `get_cell` calls. V4 already handles references using [a shared slot copy](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs). Those V2 counts measure where the pattern occurred. They cannot predict how many service calls remain in V4 or the speedup from V5.

The [V5 lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/cells.rs) requires adjacent operations with the same destination and cell register, language rules and exception state. It excludes cold code and any second instruction that can be entered independently. The current frame's closure already owns the captured reference. After checking the closure, capture storage and tagged cell view, the generated code reads the final value once using the original destination's ownership facts. The shared copy retains any reference before overwriting a previous owner. The intermediate cell reference needs no temporary owner.

An unset-tolerant read copies a hole so that the later name check can act on it. A strict read of a hole takes the original path. On a failed guard the code executes [both original services](../../crates/lumen-vm/src/managed/dynamic/call.rs) in order, preserving the intermediate register if the second operation raises. A single strict `get_upvalue_cell` call would change that state and could raise too early. Memory-backed cells retain their existing handling. No capture write, call, object lifetime policy or ABI changes here.

## V6 candidate · projecting fields and closure cells into numeric calls

The [numeric twin](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) can accept extra scalar arguments when [its analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/inputs.rs) proves which input supplies each read. A point passing these guards remains an ordinary object. Its caller owns it throughout the call. Projected doubles convey no address or ownership to the numeric body.

### A field cache must belong to the open context

Earlier LLVM bodies kept shape addresses and zero-based slots in [mutable module globals](../../crates/lumen-llvm/src/link.rs). The [runtime](../../crates/lumen-vm/src/managed/dynamic/image.rs) retains layouts and grown shapes only while that context lives. Destroying it and creating another against the same loaded code can reuse an address for a different, shorter layout. An old cached slot could then name the wrong field or lie outside the allocation. Reopening an already live context is rejected. This risk concerns successive contexts sharing compiled storage. The separate single-context game runs do not reproduce it.

V6 stores the shape and one-based slot in a dedicated [`Method` record](../../crates/lumen-vm/src/aot_abi/dynamic.rs) of the open context. The compiler shares the site by function and instruction position. The [field service](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) receives the same scratch register number as before. A NIL word carries the nonzero site ID and its encoded copy, an odd value above all library shape tokens. This lets the runtime reject stale or mismatched requests. It clears the scratch reply to NIL, which disables the unsafe cache in old generated code. An earlier runtime ignores the request and a new caller finds no learned entry. Using both old components retains the original risk.

The cache keeps no owner of a receiver, prototype or slot array. Each read reloads the current method vector, checks its bounds, then uses the actual receiver's current storage. A failed lookup can clear an existing record without allocating an empty one. Vector growth is fallible. A missing record or exhausted ID uses the ordinary service. A fixed layout can retain its shape when an accessor replaces a field, leaving a hole. Both the [compiled stores](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) and [managed fixed-slot store](../../crates/lumen-vm/src/managed/dynamic/table.rs) now route holes back through the normal assignment logic. A fresh NIL field is still writable.

### Conditions for moving a read to the call

* **Layout and presence.** Require a live reference, an even direct view, the exact nonzero shape learned at a plain own field read, nonzero slots and an in-range one-based slot. The [shape proof](../../crates/lumen-vm/src/managed/dynamic/table.rs) requires the full slot count to match the retained layout. `Direct.fields` counts fixed class fields only. `Direct.count` represents sequence length plus one. Neither bounds a grown record. An odd library shape and `LENGTH_SLOT` take a separate length path. Reject holes, accessors, role dispatch, inherited values and nonmatching numeric tags.
* **Callee and timing.** Evaluate receiver and arguments first. Match receiver passing, argument count and any missing argument markers. Project the live values only after the last operation that can mutate them. Group reads only for the same argument, spelling and language rules. The numeric body must be free of guest-visible effects, including through nested calls. A failed guard or arithmetic bailout must run the original call once with intact registers.
* **Closure.** The [call site](../../crates/lumen-vm/src/managed/dynamic/call.rs) must retain that exact unbound function in the current context. Match its image index and validate the captured index against that function. Require capture storage, a reference capture and an odd cell view before reading the current numeric word. Bound wrappers, ordinary objects, memory-backed cells, missing values and replaced closures must fall back. Re-read mutable cells at each call.
* **ABI.** Only the internal numeric signature grows. Keep the public service ABI, `Word`, `Method` and `Direct` sizes unchanged. Verify caller and callee parameter order, width, scalar tags, signed zero and NaN. A 64-bit run cannot establish the host and target agree on `Direct.shape` offsets for a 32-bit ABI with four-byte alignment of `u64`.

## V7 audit and V8 corrections

### A named global can change through a computed key

The V7 [numeric analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) could infer one exact function from one named global store and the absence of a matching literal elsewhere. The [JS frontend](../../crates/lumen-js/src/ir/expr.rs) can write the same property through `SetIndex`. A classic script in a fresh process illustrates the gap.

```js
lumenAuditMutable = function initialOffset(n) { return n + 1 }
function auditThroughGlobal(n) { return lumenAuditMutable(n) }
function auditKey(a, b) { return a + b }
const slotName = auditKey("lumenAudit", "Mutable")
for (let i = 0; i < 5; i++) {
  if (i === 2) globalThis[slotName] = function newOffset(n) { return n + 100 }
  console.log(i, lumenAuditMutable(i), auditThroughGlobal(i), globalThis[slotName](i))
}
```

All three calls must produce the same sequence, `1, 2, 102, 103, 104`. The two closures have the same reference tag. Checking only the outer function also misses a changed global read inside it. A global table's write counter can remain unchanged when replacing a plain value in place. Its cached address identifies a cell whose **contents** must be read again.

The V8 candidate treats the named target as a hint. [The caller](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) checks the selected function against the retained function, image index and receiver mode of the actual call site. For nested numeric calls, `requirements` follows dependencies through recursion. A global read needs a matching call site where that exact function was observed. A missing witness rules out the shortcut. Each guard reloads the global cell through the current context. [Type inference](../../crates/lumen-vm/src/ir/infer.rs) also checks whether the module can expose its globals, including through `Globals` and `NilToGlobals`.

### Mutations around an unboxed call

These are source-derived expectations for `target/lst-llvm/v8/bindingaudit.js`. They distinguish evaluation order, object layout and function identity. Execution results belong to the integration run.

| Case | Expected results in order | Reason |
| --- | --- | --- |
| `order` | `7, 7, 13, 7` | Select the method before evaluating arguments. An argument replaces it and sets `p.x` to 10. The selected method must see 10 and add 3. The next call subtracts 3. |
| `read` | `4, 4, 16, 3, 22, 4` | Reordered slots, an accessor and an inherited value must remain distinguishable. The getter runs twice for the fourth point and never again. |
| `capture` | `13, 13, 8, 21, 21, 19, 19` | Reload the numeric cell and point. A replaced child closure requires a fresh identity check. |
| `native`, then `restored` | `15, 15, 15, 8`, then `15, 15` | Keep the original `Math.imul` for the call whose argument replaces it. Nested calls must observe the replacement and restoration. |

[Projected inputs](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/inputs.rs) group field reads by argument, language rules and field name. A shortcut using a captured child must identify its actual call site. A truthiness test alone cannot establish function identity. A failed field, cell or child guard must occur before entering the numeric body. [Ordinary native calls](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/native.rs) check the evaluated native word and argument tags. Inside a numeric body, use the transitive receiver and member guards as well. A matching name on a different object proves nothing about the implementation.

### The JavaScript binding's numeric return contract

The [compiled host](../../crates/lumen-vm/src/managed/dynamic/bind.rs) and [interpreter](../../crates/lumen-js/src/embed_convert.rs) now use [one conversion](../../crates/lumen-bind/src/hosts.rs) for plain integer results in the JS binding view. Values through ±(2⁵³ − 1) return as Numbers. Larger magnitudes produce a range error. Checking the unsigned magnitude also handles `i128::MIN`. The compiled error uses `DOMAIN`, which the [JS image](../../crates/lumen-js/src/ir/mod.rs) maps to `RangeError`. The view chooses this policy because other languages also use `DOUBLE_NUMBERS`.

An explicit BigInt follows a separate path. With `DISTINCT_BIGINTS` and `aot-bigint`, [the existing integer constructor](../../crates/lumen-vm/src/managed/dynamic/big.rs) keeps even a small value such as `7n` distinct. Without BigInt support, the conversion reports an error instead of silently returning a Number. No new dependency or public ABI word is needed. A compiler may therefore specialize a successful plain JS integer result to a Number only if it preserves the range error and distinguishes an explicit BigInt declaration.

Regression cases cover both safe endpoints, their adjacent unsafe numbers, both `i128` extremes and explicit BigInts with and without the optional target capability. The managed tests are `js_integer_results_are_safe_numbers_or_range_errors` and `explicit_bigint_results_keep_their_type_or_fail_when_unavailable`. The JS host test is `integer_results_reject_unsafe_numbers_including_i128_min`. This review covers return conversion. Argument coercion and the cost of a real Ember binding still need independent evidence.

## Real Studio entry in the isolated candidate

`isolated/studio.none.json` identifies the emitted IR by SHA-256 prefix `dfea9c1970accc6f`. The image names `studio.js` at function 87. The 272,732,965-byte LLVM output has 932 registered bodies and 947 total definitions. The compiler requested `aot-bigint`, `aot-buffer` and `aot-regex`. Its report does not request `aot-bind`. This is evidence from compiling the actual project entry. Native operation identity and the behavior of a running Ember host still require a separate integration test.

The Studio output contains 4,614 object sites, 2,577 list sites and 313 two-field object sites. The textual key scan finds 185 candidate `x, y` pairs. **2,471 sites construct six-field objects**, considerably more than all two-field sites combined. Asset initialization and frequently executed coordinate math merit separate measurements. A static body size gives no estimate of frame time.

### Actual host call sites

Function 800, `startStudio`, loads global 12784 (`ember`) at LLVM line 6523382, reads 12740 (`core`) at 6523526 and looks up 12787 (`onFrame`) at 6524067. The `windowSize` value is read at 6527183 and passed into the platform object. The three setter adapters below each perform dynamic method lookup, list creation and dispatch in that order. The table gives LLVM lines in this exact Studio artifact.

| Studio JS line | Body | Method lookup | List length and construction line | Call |
| ---: | --- | --- | --- | ---: |
| 9117 | 803 · move | `transformSet` at 6531100 | 5 at 6531178 | 6531465 |
| 9118 | 804 · camera | `cameraSet` at 6531940 | 3 at 6532018 | 6532249 |
| 9119 | 805 · animate | `spriteAnimationSet` at 6532696 | 4 at 6533010 | 6533253 |

Studio JS line 9218 contains a single `core.inputMouseWheel().y` expression. Its frame callback (922) contains two static copies of this sequence. The lookups of constant 12899 are at 7020526 and 7075358, the calls through `lumen_local_137363520` at 7020734 and 7075548, and the reads of constant 678 (`y`) at 7020881 and 7075683. This does not imply two calls per frame. The distinction matters for both profiling and transformation. Start with one successful call and project the field only if its result is proven to be a fresh plain record. A missing method, replaced implementation, getter, supplied destination or exceptional result must retain its own behavior.

### Where eliminating an allocation is sound

Studio's coordinate helper is function 112. Its two-field construction sites are at 1050343, 1050599, 1050832 and 1051088. In `project` (113) the call at 1052493 is followed by reads of the returned register's fields 677 and 678 at 1052639 and 1052778. The next fresh object is constructed at 1053029. `unproject` (114) has the same pattern at 1054195, 1054341, 1054480 and 1055225.

An eligible specialization needs a known callee or a guard on the evaluated closure and its captures, compatible call rules and a fresh result on every returning path. Track the fields in language evaluation order across joins. Keep owned values rooted across allocations. For the two immediate consumers, transport the results as separate tagged values until numeric types are proven. Fall back before invoking an unknown callee. Never invoke it a second time after observing the returned object.

Two counterexamples delimit the proof. In `projectGround` (379) the caller reads the result's `y` at 2369785, calls other functions and writes `y` at 2371354. In `between` (467), reads of `a.x`, `b.x`, `a.x` occur at 2947175, 2947266 and 2947357. The middle read can execute a getter that changes the first receiver. Reuse a loaded component only when all intervening reads are proven ordinary own-data reads and no write, release, coercion or callback could invalidate it. If a purity guard fails after an earlier read, resume with the already evaluated values. Do not replay a getter.

### Cold initializer guards in the Isolated build

Function 88, the Studio initializer, has 114,675 of 124,006 `load` service sites, 4,000 of 4,614 object sites and 2,049 of 2,577 list sites. Two targeted samples show avoidable work.

* In block `%67837`, 12 pool loads precede `%67870 = call i32 @lumen_d1_new(...)`. They match the six-field sprite on JS line 4641 with texture `packed/gaits.png`, origin (1280, 570), frame (80, 114) and eight columns. Five scalar loads have unused guard calculations.
* In block `%242623`, 64 binary64 constants go to registers 1278–1341 before `%242944 = call i32 @lumen_d1_append(...)`. The first four values, 4086016, 4151552, 3822848 and 3954176, locate the run in `groundLight` on JS line 4644. Each load is preceded by `getelementptr`, a tag load, `icmp ult` against 16 and `zext`. The last sequence is `%242939` through `%242942`. None of the 64 guard values feeds a branch in this block.

The sampled lowering computed `plain(dst)` before `fast` chose only the service path in cold code. The revised [lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) takes a guard closure and evaluates it after the cold check. The two Isolated samples contained **276 removable instructions** in unoptimized text. This is a local count, with no extrapolation to the whole module or claim about instructions surviving LLVM optimization.

## Original Head IR for reference

The `16c2687e` compiler's `village.none.ll` (SHA-256 prefix `63332bdd227a4737`) contains **445 object sites and 507 list sites** among 952 calls to `lumen_d1_new`. Of the 445 object sites, 94 begin empty and 177 specify two fields. In 82 of those 177 cases the most recent textual key loads are `x` followed by `y`. Other frequent pairs include `plank/stone` (20) and `sheet/views` (14). The key counts are a screening heuristic. A branch or intervening register write can invalidate the most recent textual load. Even an exact field layout says nothing about the values' numeric types.

The [inspector](inspect_ir.py) reads the [LMD1 v2 image](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/image.rs) and joins each function index to its LLVM symbol via the actual `lumen_v1_module_code` calls. This distinguishes the coordinate helper at index 134 from two other functions named `rotate` at 534 and 566. The [runtime constructor](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) interprets its last two integer operands as count and kind. Kind 4 denotes an object and kind 0 denotes a list.

| Input and function | Index | LLVM definition line | Object sites | Field reads / writes | Clear sites |
| --- | ---: | ---: | ---: | ---: | ---: |
| Village · rotate | 134 | 446468 | 4 | 0 / 0 | 5 |
| Village · project | 135 | 448391 | 1 | 6 / 0 | 10 |
| Village · unproject | 136 | 450659 | 1 | 4 / 0 | 11 |
| Village · projectGround | 199 | 811490 | 0 | 3 / 1 | 18 |
| Village · between | 492 | 2753776 | 1 | 6 / 0 | 3 |
| Probe · points | 15 | 24905 | 2 | 6 / 1 | 9 |

These are static service calls at the `none` optimization level. The [lowerer](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) can read a field directly on a shape hit and release a reference inline. A `get_field` or `clear` site can therefore remain in the file even when a particular run never reaches it. The table excludes list construction, helper bodies and inline reference-count operations.

The four `rotate` constructors occur on alternative paths at lines 447128, 447470, 447783 and 448125. Each supplies two properties. In `project`, four input reads precede the call to `lumen_local_137363523` at line 449642. This helper contains a cached indirect call plus `call_site` and `call_native` paths. The returned register supplies fields 340 (`x`) and 342 (`y`) at 449802 and 449955. The outer object is built at 450276. In `unproject`, the corresponding call, reads and new result are at 451560, 451720, 451873 and 452749. This is the specific call boundary where a two-result specialization could remove a temporary object on a successful path.

The [independent probe](probe.js) has a different obligation. The baseline `probe.none.ll` (`1cd35bedeba2364a`) came from the initial 950-byte probe through the `m.get(42)` check, before the later `record` and `strictWrite` cases. In that IR, `points` constructs opposite field orders at lines 25152 and 25492, writes through an alias at 25960, compares identities at 26380 and 26544, and constructs the result list at 26682. For input 4 the expected list is `[4, 1, 5, 4, true, false]`. A replacement must preserve aliases, distinguish separate allocations and preserve source property order whenever observed. The probe's two records can be virtual only if every use obeys those constraints.

Reproduce the counts from the repository root with the pre-optimization artifacts present.

```powershell
rtk proxy python docs/letssettlethis-llvm/inspect_ir.py --records target/lst-llvm/head/village.none.ll target/lst-llvm/head/probe.none.ll
```

The optional report includes the registered symbols, function names, first lines, service counts and candidate key pairs. The ordinary summary matched the existing JSON for both artifacts. The decoder rejected a version-3 header, a truncated version-2 header and an incorrect literal length.

## Three distinct kinds of values

| Producer | What is observable | Safe first step |
| --- | --- | --- |
| `src/world/land.ts:22–39` | `rotate` makes a fresh point. Both consumers destructure it. The outer `project` and `unproject` results can escape. | Forward the two fields through a verified call or inlining boundary. Initially keep the outer object. |
| `src/world/elevation.ts:30–34` and `src/camera.ts:35–38` | `projectGround` changes the returned point's `y`. `Viewport.resize` stores the whole screen on `this`. | Keep writes in order and retain identity for escaping values. Guard any direct slot access. |
| `src/studio.ts:70–73` | The wheel's `y` is read once. The mouse position is passed to `magnify` and `pointAt`. | First eliminate record creation only for a proven single-use field of a proven native result. Preserve the shared pointer argument until both uses have been analyzed. |
| `src/engine/studio-engine.ts:21–24` | Setter arguments are fresh arrays. Window size is an aliased function reference. | Extract leaves only for an exact, non-retaining conversion. Track the function value through aliases. |

For game-owned objects, a numeric result needs a separate proof from the shape. In `project`, the expression `p.x - p.y` precedes `p.x + p.y - 64`. Property reads can invoke getters twice, and JavaScript addition can concatenate strings. Preserve evaluation order and the actual operand types. A conservative first implementation can forward tagged values through the temporary object, then specialize arithmetic only after numeric guards succeed. Keep JavaScript binary64 precision, negative zero and NaN behavior. Neither the math nor the allocation can be replaced with a pair of binary32 lanes by observing two field names.

### What the Ember adapter converts

| Operation | Generated Rust contract in `generated/core_js.rs` | Consequence for code generation |
| --- | --- | --- |
| `inputMousePosition`, `windowSize`, `inputMouseWheel` | Lines 750, 790 and 852 accept an optional `Dest` and return a fallible `Got<Vec2>`. The two fields are `f32` in `generated/math_js.rs:11–41`. | Preserve the host call and its errors. With no destination, widen returned fields to JavaScript numbers. A destination can change the return kind and introduces a write. |
| `transformSet` | Line 689 takes `u64` and `In<Transform>`, returning a fallible boolean. Lines 35–52 decode two position floats, rotation and two scale floats. | Preserve handle conversion and five independent `f32` conversions, including the sign changes and defaults in `src/engine/engine.ts:143`. |
| `cameraSet` | Line 780 takes `In<Camera>` and returns a fallible unit. Lines 107–123 decode position and zoom. | Keep exactly three numeric leaves. A wide load from a three-element region must never read a fourth. |
| `spriteAnimationSet` | Line 1042 takes `u64` and `In<SpriteAnimationDesc>`, returning a fallible boolean. Lines 243–263 decode four `u32` leaves. | Respect integer conversion, range errors and flags. Do not select a floating-point vector ABI for this array. |

The engine's `bind.rs:85–119` accepts records, lists and supported byte layouts through different checks. `Got::store` and `IntoRet` at lines 407–447 distinguish a value, a successful write and failure. The game's `ember.d.ts` describes just the forms it uses, including void declarations for setters whose native results can be boolean. Treat that declaration as a hypothesis. The generated engine adapter is responsible for native conversions.

## Where Lumen already specializes

1. **Binding resolution.** The [CLI](../../crates/lumen-cli/src/llvm.rs) accepts `--llvm-native NAME=FILE`. The [LLVM compiler](../../crates/lumen-vm/src/bytecode/jit/llvm.rs) stores the module name and optional signature text. The [JS frontend](../../crates/lumen-js/src/ir/mod.rs) resolves declared native imports, emits `BoundModule` and checks module presence. Its import path uses the registry of names. A free global read of `ember` does not select this import path. The current engine installs that object through its hosted `lumen_js::Engine` in `lib.rs:170–183`.
2. **Call identity.** [The compiled binding host](../../crates/lumen-vm/src/managed/dynamic/bind.rs) filters exposure and role, chooses host-specific names and assigns an index per descriptor and view. `call_bound` sets up receivers, arguments and the conversion context before invoking the entry. Those indices belong to a program instance. The [LLVM direct call helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) routes native values to `CallNative`. A compile-time copy of a process address or an assumed native index is unsafe.
3. **Record conversion.** The [record macro](../../crates/lumen-bind/macros/src/types.rs) probes one to eight plain `f32` or `f64` fields via [RecordHost](../../crates/lumen-bind/src/record.rs), even when descriptor types are disabled. The compiled host can read known fields through [RecordCache](../../crates/lumen-vm/src/table/record.rs) and construct results with fixed slots. The [hosted JS adapter](../../crates/lumen-js/src/embed_convert.rs) has its own JavaScript-specific guards for accessors, prototypes and exotic objects. Ember's generated `Leaf::write` calls `write_struct` and `H::record`. That custom wrapper does not issue the generated float-record probe.
4. **Typed signatures.** [Descriptor types](../../crates/lumen-bind/src/lib.rs) require the `types` feature and a recognized `Typed` implementation. The [signature format](../../crates/lumen-bind/src/signature.rs) conveys type and naming metadata. It cannot alone certify purity, failure behavior, retention or destination-dependent results. [ScalarEntry](../../crates/lumen-bind/src/desc.rs) is for unboxed, context-free, infallible scalar signatures. Ember's fallible wrappers need additional evidence.
5. **Machine vectors.** The [straight-line vectorizer](../../crates/lumen-codegen/src/opt/vector.rs) packs eligible adjacent stores and preserves load and guard ordering. The [LLVM lowering](../../crates/lumen-llvm/src/lower/vector.rs) handles machine vector operations. Tagged JS values, sparse arrays and mutable objects have different memory layouts. Avoid equating an eliminated object with an emitted SIMD instruction.

One compatibility gap precedes a native Studio benchmark. In the compiled binding host, `kind` has no byte-view case, `to_bytes` looks for text and `to_bytes_mut` rejects writable buffers. `aot-buffer` itself does not make the destination path work. The Studio adapter also uses typed arrays for UI, textures and polling. A real integration needs matching lifetime, aliasing, length, offset and detach rules, or an explicit unsupported diagnostic. The game services, callbacks and shipping driver belong in Ember.

### Missing numeric fields under JavaScript rules

For a generated floating-point record, an absent own field can still be inherited. The compiled float probe therefore declines the fast path. [Generated field conversion](../../crates/lumen-bind/macros/src/types.rs) tries normal property resolution before calling [`FromArg::from_missing`](../../crates/lumen-bind/src/convert.rs). A genuinely absent `f64` field uses the [compiled host's absent value](../../crates/lumen-vm/src/managed/dynamic/bind.rs), `Value::NIL`. Under the [JavaScript conversion rules](../../crates/lumen-js/src/ir/mod.rs), [numeric coercion](../../crates/lumen-vm/src/managed/dynamic/arith.rs) maps that value to **NaN**. For a required `{x: f64, y: f64}` with no custom defaults, `{x: 2}` thus supplies `(2, NaN)` if `y` is absent throughout the prototype chain. An explicit `y: null` supplies zero. An inherited getter must still run once, including any exception it raises. Test the missing component with a NaN predicate and distinguish it from zero. These semantics are specific to this conversion path. Ember's generated wrappers need independent contract checks.

## V10 candidate · preserve a failed binding result

The [managed allocator](../../crates/lumen-vm/src/managed.rs) can set the context's pending error to `ALLOCATION` and return `RESOURCE`. The old [compiled record writer](../../crates/lumen-vm/src/managed/dynamic/bind.rs) used `.ok()` while preparing field names, allocating a positional result and publishing a shaped table. That discarded the status while leaving the error pending. The [generated conversion](../../crates/lumen-bind/macros/src/types.rs) treated the resulting `None` as permission to retry the generic writer.

The new [checked hook](../../crates/lumen-bind/src/record.rs) separates three outcomes.

| Result | What the generated conversion does |
| --- | --- |
| `Ok(Some(value))` | Returns the completed object or positional record. |
| `Ok(None)` | Uses the ordinary field conversions and `record_of`. This remains valid before any observable effects, including wrong field count, unsupported layout or colliding spellings. |
| `Err(status)` | Returns the original error immediately. No second construction runs. |

After name preparation begins, an unavailable shape transition uses the prepared keys once in the same insertion routine as an ordinary record. Named and positional results both propagate failures reserving their required storage. The existing shape cache still checks the complete static field slice and view. Reserving optional scratch space before preparing names can decline the shortcut without affecting the guest.

The default `try_write_floats_checked` forwards to the existing `try_write_floats` hook. Existing host implementations continue to work. Direct callers of the old optional hook on `Compiled` now get a clean decline because that signature cannot convey an error. Generated records use the checked path. This change adds no dependency, target service or requirement for the `types` feature. The custom Ember writer continues to call `H::record`. This is a correctness change based on source review, with no claimed speedup.

## V14 candidate · primitive text method calls

The V4 scene counters record **1,599,111** lookups tagged `charCodeAt` and **1,599,111** native calls tagged `method TextUnitAt` in `target/lst-llvm/v4/scene-counters/counts.json`. The [JS intrinsic table](../../crates/lumen-js/src/ir/library.rs) maps that spelling to `ON_TEXT` and `TextUnitAt`. The managed optimization uses the intrinsic ID and receiver representation, so another frontend can use it with a different spelling.

The six called fields in `v4/scene.obj.log` have one explicit argument, a separate receiver and one result. In function 618, `coverage`, lookup PCs 116, 133, 156 and 167 feed call PCs 120, 137, 160 and 171. Each copies the current string, selected method and loop index into registers 35–37. These are the four mask reads in `scene.js` lines 5515–5518. The other sites are the decompression callback at line 5496 and a name read at line 8002. The per-site file records 1,556,873 `GetCalled` executions in `coverage` across **all** method names. It does not attribute every event there to this intrinsic or establish how many receivers are flat ASCII.

### Two independent checks

1. **At lookup**, `t_read_called` can reuse a positive entry from the current module's `found` array for non-symbol `TEXT` or `SHORT`. `t_method_slot` checks the actual named constant and the full key including `ON_TEXT`. The entry must name a valid, non-property intrinsic. The ordinary primitive field read reaches `t_builtin`, which checks the library before dynamic extensions. A missing, colliding or invalid entry leaves the original lookup in charge of extensions, hooks and errors. The shortcut retains no receiver or function pointer and never caches a guest method. Object methods, boxed strings, inherited fields and accessors still go through their existing paths.
2. **At call**, `quick_intrinsic` requires `TextUnitAt`, exactly one requested result, the receiver and argument positions that `call_any` supplies only when it passes a receiver, and the complete live native word including `NATIVE_METHOD`. This is the method already selected before evaluating the argument. An object method with the same spelling cannot qualify. `Value::as_index` accepts exact integer words and integral safe doubles. `flat_unit_at` checks the current unit mode and uses the existing `position` and `unit_value` helpers. Short text uses its inline bytes. A long buffer must be flat. UTF-16 and code point modes require ASCII, with the existing positive hint for a long buffer. Byte mode can read any byte. No scan of a long string is added.

On a call hit, the managed runtime avoids the native argument vector, receiver ownership transfers and short-text buffer construction. The register borrow ends before changing call state. The shared scalar helper preserves the native ID, call site, spread flag and result-pack handling. A cold ASCII hint, lazy concatenation, non-ASCII Unicode, symbol, mismatched mode, out-of-bounds index, coercion or multiple-result request takes the original path. That includes fallible flattening and the existing out-of-range behavior. The patch leaves the two generated service calls and surrounding register copies in place. No new ABI data, dependencies or per-site storage are needed.

The source candidate is isolated in `target/lst-llvm/v14/text-src`, with `text.diff` against its starting sources. The three Rust cases selected by `text_unit_` cover exact dispatch, cache identity, pack state, index policies, Unicode, lazy strings and fallback. [textunits.js](textunits.js) exercises strings and ordinary objects at one site, including an argument that replaces the selected method and an accessor with observable reads. The figures above describe the V4 workload. Acceptance requires comparing the candidate's output and timing with the same linked baseline. No performance delta is inferred from call counts.

## V16 candidate · small user callbacks and frame cleanup

The V7 counters and self-samples distinguish register calls made by generated code from callbacks made by a native list operation. All data below come from the respective `village-counters`, `scene-counters`, `village-samples` and `scene-samples` directories under `target/lst-llvm/v7`. The counters and samples were collected separately.

| V7 measurement | Village | Scene |
|---|---:|---:|
| Calls to the managed `CallSite` service | 1,742,450 | 1,948,851 |
| Of those, from generated one- and two-argument helpers | 1,742,227 | 1,906,095 |
| Calls to `ListSome` / `ListFind` / `ListEvery` | 136,170 / 88,844 / 35,261 | 205,273 / 90,018 / 35,318 |
| All self-samples | 937 | 3,376 |
| `call_any` / `call_cached` self-samples | 6 / 2 | 37 / 7 |
| `push_activation` / `run_activation` / `pop_activation` self-samples | 15 / 10 / 15 | 15 / 10 / 18 |
| `copy_slot` self-samples | 15 | 84 |

### Which allocations are avoidable

A `CallSite` miss in [the generated helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) can still find a direct entry in the managed runtime. For example, an unbound closure can ignore surplus arguments even when the machine helper cannot enter it directly. The counter alone cannot tell us how often the runtime allocated an argument vector.

The [list callback loop](../../crates/lumen-vm/src/managed/dynamic/library/lists.rs) exposes a more specific cost. The three predicate methods together ran 260,275 times in the village and 330,609 times in the scene. The snapshot can be empty, and a call can stop at the first match or visit many items. Those totals count list operations. Each visited callback previously passed through `library::call_with`, which reserved a fresh argument vector and cloned the accepted prefix. `call_free` could insert a receiver, `invoke` resolved the wrapper and `push_activation` bound the arguments. A single register return was turned into a result vector that `call_value` immediately consumed. In the scene sample, `call_with`, `invoke` and `call_value` account for 9, 17 and 8 self-samples respectively. The latter two serve other calls too.

### What the overlay changes

- `call_with` still computes the language's accepted argument prefix. For a live, unbound closure, `direct_callback` reuses the register-call checks in `direct_entry` and the same checked frame setup. An unbound method gets its NIL receiver. The frame records the full number given and copies only bound arguments, including real variadic arguments below the base. The current function and its captures stay rooted. The callback never overwrites the enclosing register call's continuation site.
- A hole, bound wrapper, closure default, required missing-value processing, named or constructor state, unsupported arity, absent body, generator, async body or insufficient register space declines the shortcut before executing the callback. The normal invocation path remains available. Native-stack limits and the optional fiber boundary still apply. An exception or allocation failure after entry propagates once. A suspension keeps its activation.
- Under the [single-register return contract](../../crates/lumen-vm/src/aot_abi.rs), the body has cleared registers after zero, including scratch. The runtime moves out register zero and still releases every vararg, activation owner and target, with the original trace bookkeeping. This avoids a second sweep in direct calls and initializer exits. Ordinary pack and error exits still clear the whole frame. A callback returning one register clears the old pack before popping without constructing a temporary result vector. Consumers of a one-item pack retain its now-empty storage for reuse. This may keep capacity allocated longer, with no guest values retained.

The managed patch leaves generated argument copies, closure identity guards, list snapshots and the per-visit construction of the callback inputs in place. The scene's generated one-, two- and three-argument receiver helpers account for 224 self-samples in total. Future work on these helpers and `copy_slot` should first establish which incoming values are dead on every normal, throwing and suspension edge. Moving an argument that is still needed on a fallback path can change observable ownership.

The isolated comparison uses `target/lst-llvm/v16/calls.diff` against its starting sources, with changes confined to `managed/dynamic/{call,library,image}.rs`. The four `callback_direct_` tests exercise equivalence to the ordinary callback, checked arity, bound/default misses, live caller sites, varargs, result packs, error cleanup and cached register calls. [calls.js](calls.js) combines short-circuit predicates, repeated closure changes, rest parameters, bound methods, nested callbacks and a throw followed by another successful call. V7 supplies baseline evidence. Measure the effect with the same generated object and driver, and check output equivalence before attributing a speedup.

## V15–V16 safety audit · closure identity and hidden arguments

The review follows the live source at integration. The proposed changes to [numeric call analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) and their IR tests are in `target/lst-llvm/v17/identityaudit.diff`. The findings below are from source review. Neither counterexample was observed in the game.

### Two places where the argument list can diverge

| Case | Observable difference | Proposed correction |
|---|---|---|
| An unchecked fixed-arity function receives surplus arguments and executes a counted `Op::Varargs`. | The [runtime](../../crates/lumen-vm/src/managed/dynamic/call.rs) discards the surplus and returns NIL for the first vararg. The numeric twin could keep the surplus in its signature and return the discarded value. A method's receiver occupies its own parameter position. | After including the receiver and enforcing checked arity, truncate the fixed-arity signature to its declared parameters. Keep every argument for variadic bodies. Argument expressions have already run. |
| A typed-list predicate or reducer declares its fixed numeric prefix and reads a variadic argument. | [The library](../../crates/lumen-vm/src/managed/dynamic/library/lists.rs) also supplies the index and collection. A predicate testing the truth of its first vararg is true at index one under JS rules. A [scan](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/streams.rs) passing only the numeric prefix sees NIL at every index. | Leave variadic list callbacks on the library path. The generator pipeline separately proves the exact one-argument callback call. |

These are general IR cases. JS rest parameters normally use `RestList`, which already prevents this pure numeric lowering. The proposed `identity_audit_` tests construct a counted `Varargs` directly, covering both the fixed and variadic signatures, checked surplus rejection, receiver placement and the positive fixed-callback scan control.

### Guards that remain necessary

- [Parameter forwarding](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin/inputs.rs) nominates a target. Conflicting targets suppress the hint. A hint in an ordinary body uses `Kind::Method`, which requires the selected live closure to pass [the scalar guard](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs). A twin starts from its checked key, without inheriting those ordinary-body hints. Method replacement during argument evaluation must keep the original selected callee for this invocation.
- The [managed entry](../../crates/lumen-vm/src/managed/dynamic.rs) retains an actual unbound closure. Its aligned pointer cannot equal the odd `IDENTITY_ONLY` witness used for dropped extras or a real vararg area. [The ordinary helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) compares the full word before copying a frame. Only the scalar guard removes the marker, then checks the exact pointer, image function index and receiver convention. The live closure supplies any captured values. Native hooks use separate records with a zero function field.
- [Map method lookup](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) must exclude present own or inherited fields and accessors before recording a library method behind an absence. Its reserved prototype marker requires a matching nonzero receiver version **and** the unchanged watched-prototype counter. The separate own-native cache uses the receiver version alone for a present own native. Neither rule permits a same-shape object to stand in for the selected receiver. Watched tables close the plain replacement and direct field-store shortcuts.

### Host boundaries to resolve separately

Generated `lumen_program_open` registers each body once. The lower-level `lumen_v1_module_code` also accepts a replacement after a call site has retained a body address. An embedder supporting code replacement needs a documented invalidation protocol covering specialized code as well as cached entries. This predates the new identity marker.

The [watched-table and global generations](../../crates/lumen-vm/src/managed/dynamic/table.rs) are process-wide. The separate relaxed load and store used to increment them can publish an earlier generation if independent contexts mutate tables on different threads. Generated guards also read these addresses with ordinary loads. Concurrent embedding would need a consistent design at both layers, such as context-local counters or monotonic atomic updates paired with atomic guard reads. The single-owner scene evidence does not establish safety for that configuration.

## V18 candidate · capture immutable parameters by value

The V7 counters point to the boxes around captured arguments. `bridge` and `forestEdge` alone account for 679,720 of 709,308 village `NewCell` calls and 814,920 of 1,060,461 scene calls. Both pass fresh callbacks to ordinary method lookups. A replacement for `some`, `find` or `every` can retain a callback, compare it with another one or call it after the creator returns. **Keep the closure and its owned captures. Remove a box only where its address and subsequent writes cannot be observed.**

The following are existing V7 service counts from `target/lst-llvm/v7/{village,scene}-counters/sites.json`, with site identities from the matching `*.obj.log` files. Candidate counts use those same inputs. They are opportunities for a new build, not measured reductions.

| Creator | Village cells | Scene cells | Village candidates | Scene candidates | Evidence |
|---|---:|---:|---:|---:|---|
| `bridge` | 270,400 | 405,600 | 270,400 | 405,600 | Village function 139 and scene 140 box both coordinates at instructions 0 and 1. The callback reads slots 0 and 1. The forwarded river function stays unchanged. |
| `forestEdge` | 409,320 | 409,320 | 108,862 | 108,862 | Village 185 and scene 186 box the index first. Both callbacks read that same binding. The initialized-later tiles and reservation cells and the conditional tree result stay boxed. |
| `waterMask` callback | — | 135,200 | — | 135,200 | Scene 579, source line 5124. The index is boxed at entry, even though only 72 executions make the nested closure at instruction 19. |
| **Total at these sites** | **679,720** | **950,120** | **379,262** | **649,662** | **53.5% and 61.3% of all V7 cell creations respectively.** |

The pathfinding `visit` is a different case. `reachable` creates that closure five times per recorded run and a second closure another five times. The 675,657 `load` service hits under village 177 or scene 178 are not 675,657 new closures. Its seen and queue variables use raw capture, an unset-aware read and a named check. They are initialized after creation. The existing captured-cell read shortcut preserves those checks. Scene 581 `waterDecks` also has a 67,600-hit loop cell. Proving per-iteration initialization needs a separate control-flow proof.

### Proof and limits

`target/lst-llvm/v18/closures.diff` proposes a closed-program pass between declaration and register fitting. It rewrites entry `NewCell` and local `GetCell` into ordinary copies, and the corresponding child `GetCapturedCell` into `GetCapture`. The current managed closure creation path already retains values in upvalue slots and includes them in the GC traversal. A reference still denotes the same object. The pass runs before type, ownership and twin analysis so those passes see the new representation. No new runtime service, frame address, capture count, argument convention or image layout is needed.

- A box must have its own register in the entry prefix and hold an untouched parameter. Re-entry, handler edges, raw reads, mutations, extra definitions, aliasing and releases disqualify it. Missing-argument markers, rules preserving holes, parameter defaults and collected named arguments block this proof. A successful checked cell read cannot be replaced by an unchecked hole.
- Each affected child must have one construction site across the closed program, including initializers and exported functions. A raw capture read, forwarded capture, captured defaults or captured write prevents changing that slot. Every reader sharing the same box must qualify. Unrelated captures retain their original layout.
- The runtime's `FunctionParts` intrinsic exposes the cell objects. Its presence anywhere in the closed module disables the pass. The proposed shared intrinsic scan includes nested library declarations, constant aggregates, defaults, methods, properties and explicit operations. It also makes the existing mutable-global analysis conservative about nested native constants.
- This proof covers generated entry points. Invoking an internal child directly with an empty environment through the low-level `lumen_v1_module_run`, or externally replacing its body, falls outside that closed-program assumption. Embedders requiring arbitrary such entry need to supply those extra roots or disable this transformation.

The proposed `dynamic::captures::tests` cover escaping siblings, parent and child writes, aliasing, alternate roots and creation sites, re-entry, forwarding, missing values and reflection. A differential run should also replace a collection method with one that saves two callbacks, invoke both after return, mutate a captured object through another reference and verify both closure identity and the results. Recount allocations and compare elapsed time independently. In the V7 self samples `lumen_d1_new_cell` appeared once in each profile, out of 937 and 3,376 samples. Allocation and collection are shared with other operations. The counters alone cannot predict a wall-clock percentage. This section records source review and a proposed patch. Build, execution and validation belong to the integration run.

## V19 review · two field layouts and borrowed comparisons

I found no new lifetime or aliasing violation in the two-layout lookup. This is a source review of the proposed V19 cache against V18. Throughput needs a same-input comparison because each primary miss now inspects a second layout.

- [The runtime](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) saves a plain own slot only for a nonzero, even, lasting shape and a position below `MAX_FIELDS`. A different plain shape displaces the previous primary into the second position. A missing or uncacheable value clears both. Length entries are separate. The receiver and its backing array are never retained by these plain records.
- [The field reader](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/borrowed.rs) indexes the open context's method array by the one-based site for the actual unit and instruction. Old `Method` layouts already initialize `proto`, `passes` and `slot`. Older services use zero or one in `passes`. Only larger values enable the second layout, whose one-based slot is `passes - 1`. Existing primary-only readers ignore this encoding. Pre-context-cache services leave the new context site cold. Unmarked legacy callers receive a zero scratch reply from current services.
- The reader rechecks the shape and reloads the receiver's current `slots` or `writes`. The shape guarantees the slot count. The explicit range check also excludes zero and the length sentinel. Layout deletion, weak sweeping or adding a getter can leave a hole without changing the shape. Ordinary copies and stores reject the hole. A borrowed comparison requires a present word, and numeric reads require the exact numeric tag. A role-based or called field cannot enter this twin path. Ordinary [copy_slot](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs) retains the source before dropping a possibly identical destination owner.
- [The twin](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) accepts only a strict comparison against a text constant. `text_is` reads that constant from this context. Short text keeps the unit mode and length in its bits, while name hints have no effect. Equal long-buffer identities suffice. Distinct long buffers and unsupported values return to the ordinary body. The IR verifier rejects changes in text units or indexing base within a module. These checks agree with [managed equality](../../crates/lumen-vm/src/managed/dynamic/arith.rs).

### Independent V17 case · an index hook before the field

A program can declare `Hook::GetIndex`, enable `PROTOTYPE_FIELD` and store a callable under the corresponding own name of a list. A list with a present item and no prototype can still advertise readable elements. In `rows[i].state === "open"`, [t_find](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) must run the hook before consulting the item. The hook can increment a counter and return a different record. Reading the element directly skips both its result and its effects. The analogous write can bypass an own `SetIndex` hook. A plain-field shape guard later in the expression cannot repair this earlier skipped operation.

The proposed `target/lst-llvm/v20/bind-review.diff` shares a compile-time predicate between ordinary indexed access and the instruction decoder for typed code and twins. Only the matching hook declaration in a mode permitting an own hook disables that direct operation. Raw iteration retains its independent checks. The [JS declarations](../../crates/lumen-js/src/ir/library.rs) used by the scene have neither index hook, so this guard adds no run-time work there. The proposed `own_index_hooks_only_block_the_related_element_operation` test and the added case in `borrowed_reads_follow_nested_containers_but_cannot_escape_or_mutate` cover hook direction, prototype-only mode and the nested comparison. I did not run builds, tests or benchmarks for this review.

## Changes from this review

- The compiled record-result cache now compares the complete static field slice by pointer **and length**, together with the binding view. Two- and three-field prefixes of the same declaration can share a starting address. Previously they could select a shape with the wrong number of slots. [The fixed-table constructor](../../crates/lumen-vm/src/managed/dynamic/table.rs) requires an exact match.
- [Field::distinct_names](../../crates/lumen-bind/src/record.rs) now checks the host's actual spellings in one place. Both hosted JS template creation and compiled record construction use it. A collision declines optimization, preserving the ordinary insertion order and last value. Up to eight fields use stack scratch space on a cache miss. Longer lists use a fallible allocation. Existing cache hits bypass this work.
- The [shared read plan](../../crates/lumen-vm/src/table/record.rs) already includes width in `Plan::matches`. Its template cache also checks slice identity. Neither required a parallel fix. Positional value records still retain declaration order.

These changes harden existing fast paths and remove a temporary heap allocation from small hosted JS template preparation. They do not identify an unregistered native operation or establish a measurable game speedup.

## Implemented receiver and short-name changes

**Borrow the original receiver during a field lookup.** In [`t_read_hops`](../../crates/lumen-vm/src/managed/dynamic/table/access.rs), the [field service](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) lends the first receiver through `Regs::peek`. This avoids a retain and a release on a reference. Only a prototype reached after a miss needs another owner. The existing rules, role checks, slot validation, hole handling and hop limit remain in force. [`plain_at` and `prop`](../../crates/lumen-vm/src/managed/dynamic/table.rs) return the field value with independent ownership. The register borrow ends before storing that result, including when source and destination overlap. An inline slot hit already bypasses this code.

Check a returned child reference that survives dropping its parent, a field pointing back to the receiver, a result written over its receiver register, two different shapes at one site, an inherited field and a getter with a visible invocation count. Exercise a table-based missing-key chain on a frontend whose rules allow one. Verify the last receiver is released and no borrowed payload survives allocation or re-entry.

**Compare short binding names in their existing representation.** [`same_text`](../../crates/lumen-vm/src/managed/dynamic/bind.rs) now compares the bytes exposed by [`Short::of`](../../crates/lumen-vm/src/managed/dynamic.rs) with the requested spelling. It avoids building a temporary string buffer in `Value::with_text` and retains the prior conversion path for other representations. This benefits declaration-to-slot resolution on a read-plan miss, searches for module field constants and named argument matching. A warmed read plan directly accesses validated slots. Record creation retains the **full original constant**, including its module name hint. The Isolated snapshot, V2 overlay and working tree agree on these two changes.

Check empty and maximum-width inline names, a longer key, equal prefixes with different lengths, names with non-ASCII bytes, a constant tagged with a name hint, and snake/camel aliases. Exercise a record with its fields in a different order and one with an inherited field. A failed spelling or shape check must leave normal getter and conversion behavior available.

## Implementation sequence and falsification tests

| Priority | Mechanism | Required evidence before shipping |
| --- | --- | --- |
| 1 | In shared IR, track a fresh plain record through exact calls, branches and destructuring. Materialize once on escape or decline the transformation. | Fewer record constructors and property services on the non-escaping path. Check independent names and sizes, branch joins, mutation, alias comparison, getters, proxies, thrown conversions, duplicate keys, spread and captured references. |
| 2 | Derive guarded native-call facts from an exact module, host view, descriptor, ABI version and current function identity. Reuse `lumen_bind::signature` and existing call dispatch. | Rebinding a global, replacing a method, using an identically named JS function or loading a different module must keep normal behavior. An extracted reference to the original callee should stay valid. Preserve receiver, arity, exposure and argument evaluation. |
| 3 | Have Ember's generator declare supported leaf layouts and fallibility. Let Lumen consume those facts through a shared optional adapter. Start with no-destination results and fresh dense numeric arrays. | Compare every input leaf and error against the generic thunk. Include holes, typed arrays, optional destinations, insufficient bytes, integer boundaries and a deliberately failing host. A failed guard before dispatch can take the generic path. A host error after dispatch must never repeat an effect. |
| 4 | Measure first, then consider packing proven independent scalar operations. | Compare allocation counts, native dispatch counts, object size, optimized IR and repeated end-to-end timings. Inspect actual vector opcodes separately. Require matched output for both headless workloads and a separate real-host trace for native claims. |

Keep any new signature reader optional on the compiler side. Use the existing `aot-bind` target boundary and test with it both enabled and disabled. A numeric-only target must continue to omit dynamic records, the managed heap and the signature reader. Do not introduce game names, bundle locations or fixed result patterns into Lumen.

## Focused regression checks

The `record_results_` filter covers six managed tests and one binding test. They exercise complete short and long spellings, both prefix orders through actual managed reads, host-dependent collisions, wider layouts, a full shape branch, a clean decline before allocation and exhaustion with all managed objects rooted. The [image fixture](../../crates/lumen-vm/src/managed/dynamic/image.rs) is shared with the existing parser test. The [mock host](../../crates/lumen-bind/tests/mock_host.rs) also checks that a generated floating-point result preserves a terminal error and never invokes the ordinary writer on that path.

The `own_native_` filter covers dictionary mutation, deletion, accessor replacement, same-shape receivers, slot records, owner counts, receiver disposal, counter exhaustion, weak and scope objects, role-based lookup and an uncacheable site. For generated code also exercise rebinding a namespace, a method replaced during argument evaluation, a throwing getter, and two different names on a single receiver. Recount the four `hash` sites and compare the complete output independently.

The `shaped_literal_` tests exercise distinct object identities sharing a shape, independent writes, exact child ownership, negative zero, a changed second key, map versus object layouts, a stale first-key hint, duplicate keys, removal on nil, empty records and an invalid source width rejected before consuming any values.

The `captured_cell_` tests cover register aliasing and both unset policies. They generate LLVM for a captured read with and without an intervening publication of the cell. The tests verify the module, inspect the fallback calls and compare the number of generated ownership helper calls. For runtime coverage, compare a captured read before initialization, a caught exception with the variable's name and a captured object that changes between loop iterations.

The `field_site_` tests cover legacy callers, missing and mismatched site IDs, two successive contexts with different slot positions, reads and writes, receiver ownership, absent records, length sentinels and an accessor that replaces a field without changing its layout. For numeric callers, also compare two closures with different cells, aliasing arguments, a mutation during argument evaluation, a missing receiver and reads under different language rules.

```powershell
rtk cargo test -j 2 -p lumen-vm --no-default-features --features aot-bind --lib record_results_ -- --test-threads=1
rtk cargo test -j 2 -p lumen-bind --no-default-features --lib record_results_ -- --test-threads=1
rtk cargo test -j 2 -p lumen-bind --test mock_host float_record_ -- --test-threads=1
rtk cargo test -j 2 -p lumen-vm --no-default-features --features aot-dynamic --lib own_native_ -- --test-threads=1
rtk cargo test -j 2 -p lumen-vm --no-default-features --features aot-dynamic --lib shaped_literal_ -- --test-threads=1
rtk cargo test -j 2 -p lumen-vm --no-default-features --features aot-dynamic-lowering --lib captured_cell_ -- --test-threads=1
rtk cargo test -j 2 -p lumen-vm --no-default-features --features aot-dynamic --lib field_site_ -- --test-threads=1
```

The second command includes the package's development dependencies. It cannot establish a minimal deployed feature set. Compilation, execution and validation results belong to the coordinated build report.
