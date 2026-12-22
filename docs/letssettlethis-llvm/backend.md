# Let's Settle This on LLVM | Backend review

This is a record of one review of the LLVM backend. Its counts and IR excerpts belong to the builds named beside them, not to the current code.

The first place to look for smaller generated code is the boundary between Lumen's register frame and its runtime services. A scalar constant going into a slot that cannot own a reference needs only stores. A load into an unknown slot may also need to release its previous value. Those cases should produce different machine code. A second opportunity is to separate a service's **effects** from the **status** a valid call can return.

This review covers the standalone dynamic backend. The [type review](types.md) and [binding review](bindings.md) cover the inputs to specialization. The simulation, counting-renderer bundle and actual Studio entry are separate workloads. A smaller IR file or fewer static service sites alone cannot establish a frame-time improvement.

**Main result.** The first isolated changes reduced simulation IR at `speed` by 17.31% and conditional branches by 21.41% relative to Before. Both executables in that comparison hit the same route error. The subsequent JS numeric-key fix resolved the route failure. In the later v2 build, both simulation states and the independent stress program matched Node. Indexed reads, field reads and comparisons accounted for 48.1% of measured service calls. See [the v2 evidence](#v2-dispatch-literals-and-executed-services) and [the integration record](validation.md) for the scope of each comparison.

For runtime cost, start with [executed services](#v2-dispatch-literals-and-executed-services), [native math](#v6-direct-unary-math-calls) and [the two-slot experiment](#v7-experiment-with-two-inline-field-slots). The [combined report](README.md) and [integration log](validation.md) contain the interleaved timing results and identify the tested compiler and runtime pairs. The historical IR sections preserve earlier hypotheses.

## What goes through the compiler

The game harness in `tools/lumen-bench.mjs` uses esbuild's ES2020 IIFE output. It includes game code, a driver and, in the scene case, packed artwork metadata and a counting engine. The harness warms both settlements for 50 ticks and times another 300 each. The scene case also builds a view, draws it, warms 10 frames and times 60. It cannot measure GPU rendering or real host crossings.

| Input in the game's `.ember/perf` | Bytes | SHA-256 |
|---|---:|---|
| `village.js` | 161,683 | `7c7dceff6c1d7c959a3e7f1632fe2f8352a6552e913b839d0e30f7776b23503d` |
| `scene.js` | 3,813,443 | `cedf646d9307beae5505feebb0d0d136438ee7fb357af8e49b5e0aa3527a60b7` |

These are hashes of the files inspected here. The game was at `ff35fb1`. Studio uses the game's `.ember/village.js`, copied as `target/lst-llvm/studio.js` with SHA-256 `f99f19be589c5cd57fa2d44883a1e4d5aedb2f5237c4af0101e480f8861c73d4`. Its packed artwork and real host calls make it useful for inspecting generated code even when a standalone driver cannot provide the engine.

## Controlled comparison of Before and Isolated

The artifacts are under Lumen's ignored `target/lst-llvm` directory. **Head** is the original compiler at `16c2687e`. **Before** is the private pre-edit snapshot in `base-src`, including earlier JS update and spread-call changes. **Isolated** uses `isolated-src` to separate the candidate from other work in the live checkout. The table compares the same simulation input and LLVM optimization level. The older Head audit appears separately below.

| Metric | Before none | Isolated none | Before speed | Isolated speed |
|---|---:|---:|---:|---:|
| Textual LLVM bytes | 118,523,380 | 98,167,383 | 94,019,498 | 77,747,950 |
| LLVM definitions | 614 | 614 | 614 | 614 |
| Conditional branches | 191,699 | 150,919 | 185,308 | 145,639 |
| Floating comparisons | 2,111 | 1,886 | 2,036 | 1,842 |
| Dynamic service sites | 49,747 | 47,155 | 49,984 | 47,694 |
| Clear | 18,922 | 18,634 | 19,623 | 19,349 |
| Load | 6,956 | 5,727 | 6,674 | 5,658 |
| Copy | 2,033 | 2,033 | 2,009 | 2,014 |
| Test | 2,252 | 1,274 | 2,245 | 1,271 |
| Compare | 1,079 | 1,051 | 1,079 | 1,051 |
| Increment | 274 | 200 | 152 | 135 |
| Get field | 3,574 | 3,580 | 3,571 | 3,571 |

SHA-256 prefixes for the four `village.*.ll` files in table order are `983945afbe59a75c`, `bb480f0b7e463600`, `8d646ff77644a8fa` and `d4824df834b7e4cd`. The full digests and service breakdowns are in the adjacent JSON files. I cross-checked byte lengths and counted conditional branches and direct service names inside the definitions in each IR file. All four totals agree with the reports. Both configurations register 599 bodies and request the same four optional runtime capabilities for this input.

Two transformations have direct evidence in the unoptimized dumps. Matching the stack-load, offset-136 add, pointer conversion and rule-store sequence yields **51,733 → 599** sites. Matching the immediate zero-status test on the result of a register clear, copy or load yields **27,303 → 0**. Before had 18,314 such tests on clears, 2,033 on copies and 6,956 on loads. The calls themselves remain where necessary. The net reduction of 40,780 conditional branches also includes changes to lowering and to the paths that remain reachable.

### Which functions now qualify for full optimization

The two unoptimized dumps each use only branches and returns as terminators. Counting those inside the matched program body definitions gives **349,033 → 298,795** blocks. No body gained blocks. The number above 1,500 fell from **62 to 53**. Nine bodies newly qualify for the main LLVM pipeline, including `reachable`, `move`, `forEachInRadius`, `cropPlots`, `storedGoods`, `convertEnemies`, `send`, `unitPositions` and unnamed body 3. Twelve of the remaining 53 have 1,501–1,800 blocks. Use counts **before** the optimizer to classify bodies. Optimized output can contain switches and named blocks.

| Simulation function | Body ID | Blocks before optimization, Before → Isolated | Service sites at speed, Before → Isolated |
|---|---:|---:|---:|
| Unnamed body 133 | 135266437 | 6,693 → 3,519 | 5,542 → 4,984 |
| `shape` | 135266465 | 980 → 812 | 72 → 128 |
| `tileIndex` | 135266469 | 71 → 69 | 8 → 8 |
| `distances` | 135266542 | 1,237 → 1,097 | 144 → 135 |
| `shortestPath` | 135266550 | 3,519 → 3,079 | 393 → 366 |
| `grid` | 135266579 | 6,590 → 5,641 | 797 → 772 |
| `orderUnits` | 135266764 | 11,622 → 10,142 | 1,427 → 1,392 |
| `tick` | 135266792 | 3,898 → 3,373 | 461 → 444 |

**One local regression in Isolated disappeared in v2.** At `speed`, `shape` was the only registered body with more total service sites. Its definition grew from 110,381 to 161,308 bytes, measured from `define` through the closing brace. Both unoptimized dumps contain 16 calls to `lumen_d1_new`, including seven duplicated argument tuples. The optimized Before body contains nine sites, one per tuple. Isolated retains all 16. The two versions are below the large-function cutoff. In the later v2 dump the same definition is 87,416 bytes at `speed` with 72 service sites, including nine calls to `lumen_d1_new`. This function builds the two footprint descriptions at startup with `shape(0)` and `shape(1)`. The 56 extra sites in Isolated give no estimate of the number of additional runtime calls.

There are smaller local increases too. In the unoptimized simulation 26 bodies gained a total of 45 clear sites, including six in `shortestPath`. Five bodies gained six get-field sites, including two in `advanceUnits`. The get-field increase disappears in aggregate at `speed`. At that level the module still has five extra copies. Check individual release and fallback paths when changing these operations.

## v2 dispatch, literals and executed services

The following measurements come from `target/lst-llvm/v2`. This build includes the JS numeric-key rule, resume dispatch, cold guard changes and a shared loader for constant runs. Its results capture their combined effect. I used the adjacent JSON reports and inspected selected definitions in the LLVM files. The integration owner ran the executables and compared them with Node. The independent [stress generator](make-probe.mjs) exercises initialization, holes, mutation and resumption. It and the village simulation passed their output comparisons. Scene and Studio are separate inputs. See [the integration record](validation.md) for their runtime status.

| v2 dump | LLVM bytes | Conditional branches | All switches | Service sites | Literal runs | Slots in runs |
|---|---:|---:|---:|---:|---:|---:|
| Village none | 97,218,412 | 145,779 | 293 | 46,372 | 163 | 815 |
| Village speed | 77,102,749 | 142,408 | 1,761 | 46,871 | 163 | 815 |
| Scene none | 240,291,647 | 345,258 | 507 | 121,678 | 6,188 | 112,650 |
| Scene speed | 189,452,607 | 335,964 | 2,875 | 121,638 | 6,188 | 112,650 |
| Stress none | 8,077,611 | 10,454 | 27 | 3,978 | 27 | 271 |
| Studio none | 249,777,995 | 360,070 | 508 | 126,295 | 6,192 | 112,668 |
| Studio speed | 197,027,881 | 350,139 | 2,981 | 126,087 | 6,192 | 112,668 |

SHA-256 prefixes in table order are `8bcfa1b749044398`, `a990137eea0abbbe`, `255e40b4fba9bde3`, `edd75b91a17f608c`, `1e5b385f2fbc80e1`, `7afeeadb4d2e9cba` and `8944cd9f7411ff3e`. Relative to Before, v2 village at `speed` has 17.99% fewer textual bytes and 23.15% fewer conditional branches. A switch may introduce several machine instructions. The branch percentage alone cannot quantify dispatch speed.

### What changed in the IR

In village `grid` at `none`, the entry rotates the resume argument with `llvm.fshl.i32`, subtracts two and switches on the result. At `speed`, LLVM folds the subtraction into the case labels. The first pair becomes 2 and 3. Fresh entry takes the default. I checked the four previously long chains at `speed`. Each now has one entry switch with no chain of `icmp eq i32 %2` comparisons. The switch has 200 case labels in `orderUnits`, 120 in `grid`, 84 in `tick` and 36 in `shortestPath`. Studio `draw` has 144 labels and the same dispatch sequence. The module-wide switch totals also include switches introduced elsewhere by LLVM.

The additional village definition is a local helper. Unnamed body 133 calls `lumen_local_139460608` 163 times in both dumps. Its 815 assignments explain the change from 5,727 to 4,913 static `lumen_d1_load` calls at `none` across the module. Each former call in those runs becomes an index in a data array, and one load site inside the helper serves all of them. The scene report puts all 112,650 batched slots in its own body 133. The loader still calls the runtime once per element. Further reductions in execution cost require a separate change to the work done per element.

### Where the simulation actually entered the runtime

The [counter tool](profile_services.py) recorded **66,208,423** calls in `v2/village-counters/counts.json`. These count crossings from the linked program into the runtime, including warm-up and initialization. They exclude inlined hits and runtime-internal calls. The percentages describe call frequency. There is no cost weighting or time measurement here.

| Service | Static sites at speed | Executed calls | Share of calls |
|---|---:|---:|---:|
| GetIndex | 571 | 13,745,427 | 20.76% |
| GetField | 3,574 | 9,151,270 | 13.82% |
| Compare | 1,051 | 8,950,029 | 13.52% |
| GetCell | 1,209 | 4,555,064 | 6.88% |
| CallNative | 9 | 4,431,138 | 6.69% |
| Next | 360 | 4,145,801 | 6.26% |
| GetCalled | 1,165 | 3,977,755 | 6.01% |
| Test | 1,272 | 2,904,073 | 4.39% |
| Clear | 19,355 | 2,706,719 | 4.09% |

**Fields and comparisons.** Reads of `tiles`, `x`, `y`, `world` and `kind` together account for 7,676,824 GetField calls. Each field name can occur on several unrelated shapes. A separate count found 6,403,437 comparisons of an INT left operand with a NUM right operand. The [type review](types.md) discusses exact conversion and bailout. Neither a field spelling nor the CallNative count establishes an Ember binding. See the [binding review](bindings.md) for the required identity checks.

**Clear.** The counter inspected each destination before clearing. The slot total equals the call total, so each observed call cleared one word. Of these, 2,706,340 held counted values, 305 held NIL and 74 held other plain values. A fresh plain-value guard at every remaining service call could have avoided at most 379 calls, or 0.014%. [Direct release](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) and inline overwrite paths already handle many cheap cases. Many static sites are the alternate branch for a destination that might own a reference. Keep compile-time elimination for proven plain slots and measure code size separately. Optimizing the remaining releases requires a proof of ownership or lifetime.

**Indexed and cell reads.** In the v2 `speed` IR, `cellAt` values `%469` through `%475` and `grid` values `%2315` through `%2320` show the same narrow guard. The source must have tag 3 through 15 and the destination must have a tag below 16. At the indexed service, 10,048,268 results were INT, including 8,462,112 written to plain destinations. Another 2,180,781 were NULL, including 1,787,682 written to plain destinations. The histogram cannot distinguish the receiver's storage or the guard that failed. In particular, a NULL result alone does not establish that the receiver exposed a readable, present slot.

The later [shared slot reader](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs) addresses the latter guard. After validating the view and bounds, admit any present word. Keep HOLE on the service path for missing elements and uninitialized cells. Copy the full head and payload, retain a counted source before releasing the old destination, and never reread the source after that release. A destination can itself own the container. Keep write checks separate. For unknown index tags distinguish INT and INT32 explicitly, converting NUM only if it represents an exact integer. A contiguous two-tag range starting at INT incorrectly includes NUM. Concurrent packed-array work addresses a different receiver representation. The v2 counters predate these changes.

**Iteration.** There were 825,796 calls to Iterate. The [range lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) already handles eligible private integer ranges. In the v2 runtime, [cursor stepping](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) reads ordinary items through [`with_table`](../../crates/lumen-vm/src/managed/dynamic.rs), which also refreshes the direct view, clears absence information and can invalidate caches for watched tables. Use `read_table` for pure reads. A further improvement is to combine the cursor classification and callback-free range or item step. End any register borrow before invoking hooks or writing a result. Verify holes, changing length, exhaustion, generator callbacks and early iterator close.

**Method lookup.** In v2 `grid`, values `%128` through `%136` test the cached shape, matching nonzero prototype key, change counter and receiver flag. [The GetCalled service](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) returns immediately on a successful `t_read_site`, discarding the own-field slot hint and bypassing later method caching. For a stable own field, [the lookup](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) can provide a slot. Reload its current value on every hit. Two receivers of the same shape can hold different functions, and assignment can replace one without changing the shape. Preserve shadowing, accessor, prototype and receiver semantics.

### Scene measurements and the highest-volume functions

The scene exercises rendering logic with a counting engine. The files `v2/scene-counters/counts.json` and `sites.json` report **494,726,488** service calls. The 36,171 distinct symbol and offset pairs in the site report sum to that total across 537 symbols. I grouped by full symbol to keep functions with identical names separate. Each row below sums the calls made directly by that symbol. A call from a shared helper is counted in the helper. The counters give no elapsed time by function.

| Scene function or helper | Suffix of `lumen_local_` | Calls | Share | Largest contributions |
|---|---:|---:|---:|---|
| `hash` | 135266864 | 154,019,877 | 31.13% | Arith 98,012,649 and GetCalled 56,007,228 |
| Two arguments with receiver | 137363522 | 72,005,230 | 14.55% | CallNative 71,230,931 and CallSite 774,299 |
| One argument with receiver | 137363521 | 40,401,211 | 8.17% | CallNative 39,269,405 and CallSite 1,131,806 |
| `distances` | 135266543 | 21,296,918 | 4.30% | GetIndex 7,977,515, Compare 5,688,606 and Next 3,814,348 |
| `noise` | 135266865 | 20,333,778 | 4.11% | Arith 13,555,852 and GetCalled 6,777,926 |
| `unprojectGround` | 135266505 | 15,404,161 | 3.11% | GetField 8,764,698 and SetField 2,650,912 |
| `height` | 135266503 | 10,282,510 | 2.08% | GetCalled 6,258,394 and Test 4,024,116 |
| `riverX` | 135266441 | 8,785,995 | 1.78% | GetCalled 8,785,995 |
| `grow` | 135266904 | 7,737,454 | 1.56% | SetIndex 2,947,592 and GetCell 1,842,247 |
| `coverage` | 135266922 | 7,728,129 | 1.56% | GetCalled 5,135,040 and Test 1,534,748 |

Across the scene, Arith, CallNative and GetCalled account for **69.41%** of service calls. The two [direct call helpers](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) above account for 99.44% of CallNative. They receive calls from many functions. The method-name histogram counts 56,140,880 lookups of `imul`, 15,837,326 of `floor`, 8,229,651 of `min`, 8,011,545 of `sin` and 7,406,941 of `max`. The names describe the operations requested at lookup. The counters cannot show which function was ultimately invoked through each helper.

The clearest source correspondence is `scene.js` lines 4915–4919. The procedural `hash` function contains four `Math.imul` lookups, four XOR operations and three unsigned right shifts. All four GetCalled offsets and all seven Arith offsets recorded exactly 14,001,807 hits apiece. This one function accounts for 80.78% of all Arith and 50.47% of all GetCalled calls in the scene. The key compiler opportunity is general support for numeric intrinsics and bitwise operands with different representations.

For comparison, `distances` accounts for 87.89% of Next in this run and `at` alone accounts for 7,338,619 GetIndex calls. Of 9,467,930 calls to Clear, 9,467,071 cleared counted values. Only 859 cleared a plain word. The shared constant loader contributed 112,650 runtime loads, exactly matching the number of scene assignments in runs. These are separate opportunities with different effects on startup and repeated work.

### Safe arithmetic specialization

The [JS library](../../crates/lumen-js/src/ir/library.rs) registers `imul` as `Intrinsic::MultiplyInt32`. [The runtime](../../crates/lumen-vm/src/managed/dynamic/library/bits.rs) first converts both arguments to doubles, uses [the shared arithmetic operation](../../crates/lumen-common/src/ecma_math.rs), then returns `Word::int32`. Resolve the callee and check its actual native tag, intrinsic ID, receiver convention, argument count and requested results. Replacing a method, a getter, a nonnumeric argument with a conversion hook, or an unsupported call shape must retain the original behavior. A subsequent call can replace a method between lookup and invocation. Use the already evaluated callee.

The existing [quick intrinsic dispatcher](../../crates/lumen-vm/src/managed/dynamic/library.rs) can avoid building an argument vector for ordinary numeric calls. The LLVM path can reuse [`emit::wrapping_i32`](../../crates/lumen-vm/src/bytecode/jit/emit.rs) and a wrapping I32 multiply. A wide integer must first undergo the runtime's conversion to double unless exactness is proven. Preserve the signed INT32 result in the register. A double conversion followed by a low-word multiply differs from multiplying raw integer low words above 2⁵³.

For mixed bitwise operands, keep [type inference](../../crates/lumen-vm/src/ir/infer.rs) synchronized with [numeric lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) and [runtime bitwise rules](../../crates/lumen-vm/src/managed/dynamic/arith.rs). In the shared checkout after v2 the homogeneous bitwise emitter expects both inputs to have the result's representation. A rule change admitting NUM and INT32 pairs also needs conversion of the actual operand types. Preserve unsigned-result rules, the two-INT32 case, wide integer pairs, and the difference between signed and unsigned shifts. Include negative shifts, fractional arguments, NaN, infinity, signed zero, counts outside the word width and values above 2⁵³ in regression coverage.

The shared checkout's `wrapping_i32` uses [`Function::i32_roundtrip`](../../crates/lumen-codegen/src/ir.rs). Carry that dependency when comparing against a compiler snapshot that lacks it. Packed element access is independent of the arithmetic operation. If sharing the whole typed loop implementation, include the matching index operations, guards and ownership analysis.

### Source review after v2

I reviewed the following changes in the shared checkout separately from the measured v2 outputs. [Integration and validation](validation.md) records execution results for subsequent builds.

* The [slot-copy helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs) reads the full head and payload, retains the result, releases the previous destination and then writes the snapshot. Its safety relies on the [clear service](../../crates/lumen-vm/src/managed/dynamic/arith.rs) succeeding without calling user code, and the [managed heap](../../crates/lumen-vm/src/managed.rs) treating external counts as roots. If a destructor can re-enter compiled code in future, revisit the order of release and publication. Keep the alias case where a destination owns the only reference to the source container.
* [Slot readers](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) preserve the cache, shape and bounds guards. Only raw captures can copy HOLE directly. The unchecked plain copy requires a proved plain destination and a matching declared scalar tag. The FROM_END check leaves negative positions and values outside the signed 32-bit range to the service.
* For a dynamic arithmetic store, first read both operands and check every condition that can send execution to the service. A destination may alias either operand or hold an unrelated owner. Use `Lower::store` for an unproven destination. Keep a known result tag across the join only if both paths produce it. For native specialization, preserve the callee and arguments on a miss. Test fixed, ignored and open results separately because [call delivery](../../crates/lumen-vm/src/managed/dynamic/call.rs) can write the register or the result pack.
* `compare_scalars` uses exact numeric widening for mixed pairs with a known double. The text path tests the whole inline payload including length and mode, ignoring the name hint as [runtime equality](../../crates/lumen-vm/src/managed/dynamic/arith.rs) does. Distinct long-text addresses, boxed text, coercions, hooks and lexical ordering stay on the service path.
* [The program builder](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/program.rs) shares declarations by module ID and references by caller. Literal and slot-copy helpers have separate IDs, signatures and three pointer parameters. Keep their ID ranges disjoint from direct helpers and numeric twins.
* [Iterator stepping](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) now borrows a register only for callback-free range, present item and buffer reads. A miss takes an owned iterator before invoking hooks, resuming fibers or replacing exhausted state. List holes still yield NIL in value mode. The service writes both destination registers after the borrow ends. Check early close, a hook invoking another iterator, mutation during iteration and a result overwriting the source register.

## V4 list and tuple iteration

The scene's `distances` accounted for 3,814,348 Next calls in v2. In the corresponding village function the two iterator registers are 9 and 12. The unoptimized IR already passes scratch operands 27 and 30 to Iterate for those registers. The [existing escape analysis](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) proves that a private iterator is read only by Next or by a close without a result. Arrays of offsets in a pathfinding loop are one example. This proof applies to any frontend that emits the corresponding operations.

The [compiler](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) and [runtime](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) now use the same three private scratch registers for an integer range or a list or tuple value cursor. A new list cursor needs only the zero-based physical position in scratch. The iterator register owns the source itself, so overwriting it, leaving the activation, exhausting the cursor or closing it releases the owner. It remains valid if a different register holding the source changes, or if the original source register is the iterator destination.

The [service contract](../../crates/lumen-vm/src/aot_abi/dynamic.rs) keeps the original register operands and mode intact. The compiler opts in by writing a marker into the unused auxiliary field of the first dedicated scratch word. That word starts as NIL or holds an integer position from earlier use. The runtime checks for those tags and the marker. Older code supplies zero auxiliary bits. Older runtimes ignore the request and return their ordinary iterator. On the new path the runtime selects a marked REF only after resolving iteration hooks, unboxing and the requested mode. Existing iterators, hook results, keys and pairs keep the general implementation.

Each Next checks the actual tag and marker, then reloads the direct view, readable length and array address. A present item uses [the shared slot reader](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/words.rs). Only after the read succeeds does the compiler advance the position. A hole, an unavailable view or the end of the sequence goes through [the Next service](../../crates/lumen-vm/src/managed/dynamic/table/services.rs) at the same position. The runtime shares the ordinary item traversal rules. A list hole yields NIL, and tuple traversal skips holes. The first exhausted step permanently closes the cursor even if the source grows again.

The added regression cases cover the opt-in boundary, register aliasing, repeated and early close, tuple and list holes, mutation and reallocation, loss of a direct view, ownership of a yielded reference, one-based key and pair modes, and shared iterators. A code-generation test checks that an ordinary REF, a closed marker and unrelated tags cannot dereference a source. The validation owner records results in [the integration report](validation.md). Compare Next and Iterate crossings separately. Setup still resolves the iterator at runtime and an exhausted step can still enter the service.

## V5 numeric native calls

The v2 counter files in `target/lst-llvm/v2/{scene,village}-counters/counts.json` record method names at GetCalled. A lookup can resolve to a replacement function. It can also precede a later LLVM specialization that bypasses native dispatch. These counts establish which names were hot on that build. They do not measure V5 allocation savings.

| Method names | Scene lookups | Village lookups |
|---|---:|---:|
| imul | 56,140,880 | 133,652 |
| floor, ceil, round, abs | 22,630,238 | 946,368 |
| min, max | 15,636,592 | 413,105 |
| sin, cos | 10,732,082 | 693,518 |
| sqrt, tanh, hypot | 776,947 | 56,376 |

The [managed dispatcher](../../crates/lumen-vm/src/managed/dynamic/library.rs) now accepts selected single-result math and bit operations with one to three numeric arguments. The ordinary [native call](../../crates/lumen-vm/src/managed/dynamic/call.rs) resolves the actual intrinsic ID and receiver first. A direct intrinsic instruction already supplies an ID. The fast path checks the arity and every register tag before changing call state. It copies INT, INT32, NUM and FLOAT32 words into a small stack array and passes a slice to the same [math](../../crates/lumen-vm/src/managed/dynamic/library/math.rs) and [bit](../../crates/lumen-vm/src/managed/dynamic/library/bits.rs) functions as ordinary dispatch. It does not substitute a different implementation of sine or approximate a transcendental.

For a native call requesting one value the path records the call site and clears the previous result pack only on success. A direct single-result intrinsic instruction leaves that pack in place. Both paths preserve the native ID for diagnostics. Missing or extra operands outside the supported arities, coercible non-numbers, hooks, open or discarded native results and multi-result functions continue through existing dispatch. The extrema implementation now borrows its already stable argument slice and clones the selected winner. A single iterable still takes a snapshot before comparisons. The existing ordering routine retains exact integer comparisons, first-on-tie behavior, NaN and signed zero.

The three `call::numeric_tests` cases compare tagged outputs with ordinary dispatch, exercise receiver placement and return-pack handling, and cover coercion, iterable extrema, nonfinite arguments, integral rounding and domain errors. See [the integration record](validation.md) for executed checks and timings. A managed call can still show up in the same service counter after its argument allocation disappears. To isolate this change, compare allocations and elapsed time on the same game state with and without `target/lst-llvm/v5/native.diff`, holding the compiler and optimization level fixed.

## V6 direct unary math calls

[The numeric helper](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/native.rs) and [numeric twins](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) can now call the existing [target C functions](../../crates/lumen-vm/src/math.rs) with a single double. The ordinary helper looks for referenced aliases or literal intrinsic IDs before importing a function. It still tests the actual native word, including method flags, checks one NUM argument and requires one result. A miss reaches CallNative with all words intact. Each shared helper excludes operations incompatible with any rule set in the program. A numeric twin applies the rules at its own operation and checks the actual namespace and member identity before entry.

The target calls the same pinned `libm` functions as managed dispatch for sine, cosine, square root and other unary operations. They stay on the managed path under `MATH_DOMAIN_ERRORS`. The three rounding policies use `lumen_math_round_half_up`, `lumen_math_roundeven` and `lumen_math_round` respectively for ECMAScript ties toward positive infinity, ties to even and ties away from zero. All three defer under `INTEGRAL_ROUNDING`. Native integer and binary32 words, optional digit counts and alternate log bases retain ordinary dispatch. Exact parity with the managed math implementation is the intended contract. Whole-game comparison with Node remains an independent check.

The [target manifest](../../crates/lumen-vm/Cargo.toml) now obtains its existing math dependencies through `aot-number-math`. This includes the wrapper symbols without linking the target library into the compiler. An older archive missing a referenced symbol must be rebuilt as described in [the LLVM guide](../llvm.md#whole-programs). The V6 cases cover renamed declarations, unused aliases, conflicting rule sets, untouched misses, signed zero, nonfinite results and the representable double immediately below 0.5. The bitwise comparison case needs the target math feature. See [the integration record](validation.md) for executed validation. Inspect remaining `lumen_math_*` and `lumen_d1_call_native` calls separately when comparing builds.

## V7 experiment with two inline field slots

Of 4,397,469 object creations counted in the v2 scene, 4,169,649 had two fields. The [shape cache](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) shares key layouts. Even a cache hit goes through [Fixed::filled](../../crates/lumen-vm/src/managed/dynamic/table.rs), which originally reserved a separate vector for each nonempty set of fields. These counts do not measure shape-cache hits or the number left after V6.

The optional overlay in `target/lst-llvm/v7/small.diff` stores up to two fields inside the existing boxed table when the requested capacity is at most two. It retains the normal four-slot starting reservation for open-ended growth. Both storage forms expose the same slice to lookup, replacement, iteration, tracing and weak sweeping. The initialized pair owns its values and moves with the table. It holds no pointer to itself. Reserving a third slot allocates the larger vector before moving either value. Conversion to dictionary storage reserves the destination first and transfers owners in field order. The patch adds no dependencies or changes to the compiled ABI.

The [runtime](../../crates/lumen-vm/src/managed/dynamic.rs) publishes a fresh view after the table reaches its final box. Copies start with empty views. The overlay derives both field views from a mutable slot address and refreshes the address after growth. The two regression cases cover placement, copies, direct writes, freezing, inline and spilled records, object and map growth, failed reservations, incremental tracing, weak demotion and ownership counts.

**Decision criteria.** A two-field record can save one separate allocation of two 16-byte words. The table itself may grow even when it has no fields. The example allocator uses [16-byte size classes](../../crates/lumen-common/src/classlists.rs) and reuses freed blocks. Compare actual table size, allocation counts, peak live bytes and elapsed time with the same game state and compiler on both builds. Include a list-heavy or wide-record case to catch regressions. See [the integration record](validation.md) for whether this overlay was tested or adopted.

## V8 loop lowering and typed iteration

The [search loop](../../../letssettlethis/src/simulation/pathfinding/search.ts) reads an index from an Int32 queue, loads a distance at that index and visits four offsets from a mutable list. The open mask can be Uint8 or Int32. A branch controls two writes and changes the queue bound. In the V3 village profile the following sites in `lumen_local_135266542` accounted for most of the work. The counts come from `target/lst-llvm/v3/village-counters/sites.json` and precede the V4 cursor and subsequent packed access changes.

| Site in `distances` | Executed service calls |
|---|---:|
| Inner iterator creation | 762,599 |
| Inner iterator steps, including the end test | 3,812,995 |
| First and second conditional index reads | 3,050,396 and 2,636,873 |
| Queue head and initial distance reads | 762,634 each |
| Distance reread and the two conditional writes | 763,152 each |
| Used postfix increment's intrinsic | 763,152 |

The [contiguous loop planner](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed/contiguous.rs) requires direct stride-one addresses and a simple body. The queue traversal has dependent addresses, inner backedges, short-circuit conditions and a changing tail. Its first priority is keeping the numeric values in machine registers across the scalar loop. Widening the vectorization rules would require proving the dependence order, including for overlapping views. The regression probe uses a one-element shift between two views of a common Float64 buffer, where every store affects the next load.

### Why the original loop lost the index

* The [interpreter](../../crates/lumen-js/src/interpreter.rs) returns Number for all ordinary typed-array element kinds. Before V8 the JS rules allowed [the managed runtime](../../crates/lumen-vm/src/managed/dynamic/typed.rs) to return INT for integer elements. [The typed loop policy](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs) then had to write a variable tag and payload back to the activation. A dependent subscript could lose the specialized path immediately. An ordinary lowered body can still use a checked packed helper, so the loss of a register alone does not establish a VM call.
* Integer arithmetic also changes observable results. For integer view loads, negating zero or multiplying it by a negative number must preserve negative zero. Zero remainder zero must give NaN. Squaring 4,294,967,295 must round as a Number. V8 selects `DOUBLE_NUMBERS` in the [JS frontend](../../crates/lumen-js/src/ir/mod.rs), which also covers library results and lengths. Keep host integer range checks separate from explicit BigInt results. Other policies can obtain a checked integer position from the original frame word without changing its tag. A promoted register must use its current compiler value. Wide integer comparisons still require exact conversion or a fallback.
* The V2 village IR contains intrinsic 11, `TypeName`, for the saved tail in register 19. [The frontend](../../crates/lumen-js/src/ir/expr.rs) can check for BigInt before converting a used postfix result. V8's [type-name lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) uses declared primitive names, retaining the service for payload-dependent cases. The postincrement must save the old index and perform conversion exactly once. A failed store cannot restart that increment.
* The [typed overlay](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed.rs) checks live numeric inputs at loop entry and joins compatible backedges. A general operation receives its input and handler values. A failed guard writes the starting values back at the current instruction. A new optimization can guard again only before a visible effect in that instruction. Do not retain an element pointer, backing address or an assumed length across a callback.

### Live typed iterator

The ordinary offsets list already uses V4. The typed-view case exposed a separate correctness issue. The runtime previously converted the entire view to a list before iteration. The [interpreter iterator](../../crates/lumen-js/src/builtins/array_iterator.rs) fetches the next element from the current target. In the mutation probe the first step changes the second element through an overlapping view. The second step changes the third. The expected visit order is `[1,9,11]`.

The [cursor](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) now owns the view and a position under `aot-buffer` for lenient value iteration with `ITERATOR_RECORDS`. The collector traces the view. Each step reads the current descriptor, validates the entire fixed view or recomputes a tracking view's extent, then uses the shared element reader. The iterator payload is unborrowed during a potential BigInt allocation. Exhaustion and close replace the cursor with Done and release its source. Other policies, keys and pairs retain the snapshot path. A zero-length backing store alone cannot distinguish a detached buffer from a valid empty buffer for a tracking view at offset zero. Explicitly released views are detected.

Four gated tests cover alias writes, shared position, reference release, early close, tracking growth and shrinkage, failed steps and recovery, release and snapshot modes. The isolated patch is `target/lst-llvm/v8/cursor.diff`. The independent `target/lst-llvm/v8/loopaudit.js` covers both the indirect traversal and arithmetic hazards. See [the integration record](validation.md) for builds, execution results and timings.

## V9 typed-array property keys and stores

The original [table access path](../../crates/lumen-vm/src/managed/dynamic/table/access.rs) checked the element bounds before converting a stored value. A write to an invalid integer index could skip `valueOf` entirely. A fractional key could raise immediately. The [JS interpreter](../../crates/lumen-js/src/interpreter.rs) instead performs the conversion first. This matters when conversion throws, changes the buffer or has another side effect.

The new path applies to lenient zero-based views with text keys and exact index conversion. It uses the existing canonical array-index parser for small unsigned strings and the shared number parser and formatter for other numeric spellings.

| Key | Behavior |
|---|---|
| Numeric `-0`, `0` or string `"0"` | Select element zero if present |
| `"-0"`, `"1.5"`, `"NaN"`, infinities, negative or out-of-range numeric positions | Read undefined and bypass prototype lookup. A write converts once before ignoring an invalid position. |
| `"02"`, `"+1"`, `"1.0"`, `false`, a symbol | Use ordinary property lookup. A boolean names the corresponding text key. A symbol retains its identity. |

The [view](../../crates/lumen-vm/src/managed/dynamic/typed.rs) lazily owns a traced table for named properties. Views over the same store share bytes and keep separate property tables. Ordinary properties support lookup, assignment, own checks, membership and deletion. Own and inherited accessors receive the typed view as `this`. The table stays private and unborrowed across user code. Checking ownership never invokes a getter.

After conversion the write reloads the view and checks current bounds. A partially invalid fixed view no longer exposes its surviving prefix under that policy. Tracking views use the current whole-element count. Other policies retain their existing count behavior. A fixed length above the packed ABI's unsigned 32-bit limit cannot publish a direct view. The [packed helpers](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/typed/packed.rs) must reject partial fixed views before accessing even an individually valid address.

BigInt element stores take the primitive returned by `valueOf` directly. An object result falls through to the text conversion hook. Passing a BigInt such as `9007199254740993n` through a double on the way to the element would lose the low bit. Exceptions from primitive conversion remain observable even at an invalid numeric index.

### Own properties and descriptor limits

The [own-property iterator](../../crates/lumen-vm/src/managed/dynamic/table/cursor.rs) emits the current element indices first, then ordinary string names in insertion order. Key-only operations skip element reads and getter calls. Values and entries recheck each named property after earlier getters. A deleted key cannot accidentally select an inherited value. The [object library](../../crates/lumen-vm/src/managed/dynamic/library/objects.rs) obtains symbols separately. For a typed source, `Object.assign` snapshots keys and interleaves source reads with target writes. A setter can change the next element or delete a later field. Overlapping source and target views must observe each previous write. Ordinary value iteration still visits elements alone.

The existing [JS adapter](../../crates/lumen-js/src/ir/library.rs) passes getter and setter values to `DefineAccessor`. The [VM](../../crates/lumen-vm/src/managed/dynamic/table/proto.rs) converts the key once, rejects accessors on canonical numeric names, and installs both halves together. A new named accessor defaults to hidden. Redefining an existing property preserves its enumeration state.

The [table](../../crates/lumen-vm/src/managed/dynamic/table.rs) can replace a dynamically created key with an equal module constant so later lookups can compare identities. Hidden entries use identity to track visibility. The replacement now skips hidden keys, keeping their visibility stable during lookup and active enumeration.

The adapter omits explicit `enumerable`, `configurable` and `writable` flags, and cannot distinguish an omitted accessor from one explicitly cleared with `undefined`. Data descriptors use assignment. Invalid numeric data definitions can therefore return success where JavaScript requires a throw. Descriptor reflection synthesizes a data value and flags, and `propertyIsEnumerable` currently delegates to ownership. Full descriptor enforcement and faithful reflection require changes to the JS adapter and property metadata. This batch leaves those interfaces unchanged.

The incremental patches in `target/lst-llvm/v9` are `viewkeys.diff`, `viewkeys-big.diff`, `viewkeys-fields.diff` and `viewkeys-hidden.diff`, in that order. Seven buffer tests cover canonical names, per-view ownership, symbols, invalid conversion, shrinking and regrowing a buffer, strict policies, oversized descriptors, accessor receivers and key order. A shared table test covers constant lookup of a hidden name. The [numeric-results probe](number-results.js), `target/lst-llvm/v9/viewkeys.js` and `target/lst-llvm/v9/viewfields.js` exercise mixed keys, coercion, primitive domains, getter effects and overlapping assignment. The [integration record](validation.md) identifies executed cases. This section describes source review and expected behavior.

## V10–V11 review and corrections

The integration pass uses a bounded extension to existing numeric bodies. A view read inside a leaf function can nominate a parameter forwarded through an outer helper. The caller still proves the actual view tag and current backing, a valid index at the read and an unbound closure at the normal call site. A captured leaf with only scalar inputs takes those values in capture order. The outer caller checks the identity of the child before touching those cells and requires every projected value to be a double. Calls to the same child can reuse those checked scalars in the side-effect-free portion. A getter, a different function, a hole, a computed key outside the active view or a value that needs coercion transfers control to ordinary semantics. [forward.js](forward.js) varies all of those inputs without relying on game names.

The independent code review found an escape that matters even for the oldest range optimization. An IR closure can capture the register it will overwrite. The lowered list of actions installs the function first and then describes its captures. An analysis that stops at that first write can miss the use of the old iterator. The corrected analysis visits all operands of the original instruction together and follows handler edges before applying a kill to the normal path. Only an unobserved release, a result-free close and a step with separate destination registers are permitted. An overlapping closure capture must keep the actual iterator. The new unit case constructs both an escaping and a non-escaping closure.

For a new private value iterator, an odd library shape with a separate high bit identifies support in this runtime. Only a list or tuple without names or a prototype receives the corresponding identity. The compiled guard compares the exact shape with frozen and writable variants. The high bit by itself is insufficient, including for a packed view. Older archives do not advertise direct creation. The first unboxed position starts at zero and the iterator register keeps an owner. The next step reloads the view. On a failed bounds check only a precise, nonzero length can release the iterator immediately. Missing data, ambiguous lengths, holes and other iterators retain the service path. The nil completion marker prevents a later append from reviving a completed iterator. [cursors.js](cursors.js) exercises changes to length, holes, a custom iterator and nested breaks.

The number tests include [extrema.js](extrema.js), with one to eight numeric arguments. The ordinary-call helper and numeric bodies share the reduction. Every argument must match the floating representation, the target must match the entire primitive ID and the caller must expect one result. Unordered operands leave the NaN payload decision to the runtime. No user coercion is invoked by a failed guard.

The [extra IR diagnostic](profile_twins.py) counts general entries and completed numeric returns by source unit. It compiles an instrumented copy of the pre-optimization dump, splitting the counts at the original wall-clock boundaries. A miss at an entry guard can go straight to a regular body. An internal bailout records a failed numeric return, and retrying through the ordinary body counts separately. A nested call can complete before its caller bails. This diagnostic can explain reachability but it is excluded from all elapsed-time comparisons. The [validation record](validation.md) contains the measured results.

## Head audit of the original simulation dump

I independently scanned `target/lst-llvm/head/village.none.ll` and compared it with `village.none.json` from [the report script](inspect_ir.py). File size, SHA-256, definitions, conditional branches, floating comparisons, total dynamic service calls and **every individual service count** agree. The IR has no target triple. The numbers below describe a portable module at `--llvm-opt none`.

| Metric | Clean compiler |
|---|---:|
| Bytes | 120,885,810 |
| SHA-256 | `63332bdd227a47378cba2f1a11d4d18908ae10eaa666eb64e569cf9682fbde14` |
| LLVM definitions / program bodies | 614 / 599 |
| Basic blocks / instructions | 357,892 / 2,600,034 |
| Conditional branches / floating comparisons | 195,086 / 2,307 |
| Loads / stores | 378,146 / 290,760 |
| Dynamic service calls | 50,861 |
| Clear / load / copy calls | 19,155 / 7,143 / 2,087 |
| Read-field / test / compare calls | 3,574 / 2,447 / 1,274 |

For the independent scan I counted instruction opcodes inside definitions, including calls to local helpers and LLVM intrinsics. One implicit entry block per definition plus printed block labels gives the same block count as the 354,897 branches and 2,995 returns. The embedded `LMD1` image maps all 599 bodies to definitions, with 599 calls to `lumen_v1_module_code` in the open entry. The 15 remaining definitions are outside that body set. None of the body counts below includes a callee's instructions.

| Function | `lumen_local_` suffix | IR line | Blocks | Instructions | Service sites | Clear sites |
|---|---:|---:|---:|---:|---:|---:|
| Unnamed body 133 | 135266437 | 363,889 | 6,693 | 69,179 | 5,543 | 729 |
| `generateWorld` | 135266492 | 602,945 | 8,979 | 59,202 | 1,255 | 593 |
| `distances` | 135266542 | 946,009 | 1,278 | 8,537 | 153 | 54 |
| `shortestPath` | 135266550 | 991,684 | 3,519 | 23,732 | 402 | 137 |
| `grid` | 135266579 | 1,225,730 | 6,726 | 45,990 | 823 | 348 |
| `remove` | 135266691 | 1,856,061 | 10,314 | 69,948 | 1,206 | 410 |
| `orderUnits` | 135266764 | 2,405,044 | 11,770 | 78,884 | 1,454 | 583 |
| `tick` | 135266792 | 2,708,680 | 3,898 | 25,856 | 477 | 213 |

The large-function cutoff described below would exclude **65 bodies accounting for 1,578,039 of 2,592,807 body instructions (60.9%)** from the main speed or size pipeline on this input. This includes `grid`, `shortestPath` and `tick`. The unnamed body with the most service sites includes 2,086 loads, 996 captures and 333 cell allocations. A profile should distinguish one-time construction from repeated simulation work before optimizing that function for throughput.

### Three patterns in Head

1. Lines 9,557–9,565 show the repeated sequence around `lumen_d1_load`. Load the stack from the context, add byte offset 136, convert to a pointer, store the rule index, call the service, compare its status to zero, widen, compare again and branch. I counted **52,847** such rule stores across all services and helper calls by matching the four-instruction store sequence. Index zero appeared 48,452 times and index one 4,395 times. All 599 bodies contained at least one such store.
2. Of 28,385 clear, load and copy sites, **27,777** immediately compare the returned status with zero. These comprise 18,547 clears, all 7,143 loads and all 2,087 copies. There are already 608 clears without that immediate test. This is the scale of the opportunity before interacting optimizations. Removing an unreachable failure edge can make other blocks dead.
3. Decoding the final constant index at each `lumen_d1_load` site gives 2,324 nil, 1,282 double, 86 boolean, 63 null, 18 hole and 3,370 text entries. Of the text sites, **2,460** refer to 417 distinct ASCII strings of at most seven bytes. All 234 references through this service to pool entry 125 (`bigint`) appear between `TypeName` and strict comparison in the sequence of dynamic services. There are 283 `TypeName` sites overall. The first example appears near IR line 74,967. The working tree's [JS update lowering](../../crates/lumen-js/src/ir/expr.rs) already avoids this old-value conversion when the prior value is unused. Exercise both live and discarded postfix results, prefix updates, BigInt and an object with observable conversion before attributing changes in this pattern to LLVM.

## How to interpret an LLVM dump

1. [The CLI](../../crates/lumen-cli/src/llvm.rs) selects the language, target and optimization level. An object built without a target uses the host target. An IR or bitcode dump without one is portable. For an x86-64 Windows host comparison, use the same explicit `--target x86_64-pc-windows-msvc --llvm-cpu x86-64-v2` for both artifacts. The [target selection](../../crates/lumen-llvm/src/target.rs) describes the host default.
2. [Program lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/program.rs) prepares the shared program, infers types, plans specialized numeric functions, lowers each ordinary function, builds a constant image and emits the open and main entry points. `LUMEN_VM_JIT_LOG=1` prints the prepared program and numeric specialization diagnostics. This is diagnostic output from the AOT compiler. `LUMEN_OPT_STATS=1` records phase totals. Keep both variables off when measuring execution.
3. [LLVM lowering](../../crates/lumen-llvm/src/lower.rs) resolves aliases, verifies shared SSA, simplifies pass-through parameters for applicable functions and splits parallel edges before building LLVM instructions. In this path at the starting revision there is no call to the general `lumen_codegen::opt::optimize_verified` pipeline. Changing `LUMEN_OPT_LEVEL` is therefore insufficient for an A/B test of those passes on the ordinary dynamic bodies.
4. [Module optimization](../../crates/lumen-llvm/src/lib.rs) verifies before optimization and after optimized pipelines. `--llvm-opt none` still includes frontend preparation, type analysis, dynamic lowering and legalization. Speed uses LLVM's `default<O3>` and size uses `default<Oz>`, subject to the large-function rule below.

Two independent size limits matter. [Body lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) treats instructions outside loop intervals in functions with **more than 1,500 Lumen operations** as cold. Several inline fast paths then give way to a service. Separately, a function with **more than 1,500 LLVM basic blocks before optimization** gets `optnone` and `noinline` for the main LLVM pipeline. When any such function exists, Lumen removes `optnone` on those functions and runs a second **module-wide** pipeline, `function(sroa,early-cse<memssa>,instcombine<no-verify-fixpoint>)`. These limits count different things. Threshold crossings can amplify a small improvement in lowering, and a final `noinline` attribute cannot identify a crossing because ordinary callback bodies already request it.

### Mapping symbols to functions

Use the [module image format](../../crates/lumen-vm/src/aot_abi/dynamic.rs) and [encoder](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/image.rs) when a symbol has no readable name. For function ordinal `n`, the body has ID `135266304 + n`. The open entry registers it using `lumen_v1_module_code(ctx, n, body)`. Obtain the name from function record `n` through its text constant. Check both the symbol and registration, since names can repeat. The frame uses 16 bytes per register, with tag and auxiliary field at byte offsets 0 and 4 and payload at 8. Register traffic is only a subset of all LLVM loads and stores.

The CLI's native function count is the number of registered program bodies. It excludes the C wrappers, [direct-call helpers](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) and [numeric specializations](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs). The latter may be inlined or deleted during optimization. Count calls inside function definitions separately from declarations. A call to a `lumen_d1_*` service can sit on a fallback edge that execution never takes.

## Changes reviewed in Isolated

The following describes the source edits in the isolated comparison. The Head dump predates them. The integration report records which configurations and outputs were actually checked.

### Scalar stores and redundant tests

At the starting revision `Lower::load` put all constants into the image and used `fast` for scalars. Even on a known non-reference destination, a cold instruction then called `lumen_d1_load`. On other paths an unnecessary guard and status edge entered LLVM. The edited path shares `known_plain` with `overwrite`, including [Clean::at](../../crates/lumen-vm/src/ir/live.rs) where the loop preheader has released the slot. It keeps the guard or service when ownership is unknown. A post-write type alone cannot prove the **previous** value safe to discard.

Preserve the exact IEEE bits, integer extension and tag, clear the auxiliary word, and register native feature requirements even when an immediate has no pool entry. The existing `overwrite` decision also replaces a redundant guard computation before `store`. For regression coverage, vary repeated constants, a reused register holding a counted value, a loop entered across several edges, handler paths, negative zero and a native constant.

For ASCII text of at most [seven bytes](../../crates/lumen-vm/src/aot_abi/dynamic.rs), [the runtime](../../crates/lumen-vm/src/managed/dynamic.rs) stores the characters inside the word. The new `load_text` path copies both 64-bit halves, preserving the module's name hint, and omits the retain sequence for proven inline strings. The old destination can still require release. Other text and symbols keep the retain logic. Check seven and eight bytes, embedded NUL, repeated property names, non-ASCII text and a symbol with the same spelling.

### Rules and comparisons

The new check for a uniform function moves rule selection to entry, before resume dispatch. It keeps per-call updates for mixed rules. This depends on the [runtime activation path](../../crates/lumen-vm/src/managed/dynamic/call.rs), [direct calls](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) and [specialized numeric calls](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/twin.rs) restoring the caller's rule set. Exercise nested strict and non-strict functions across ordinary returns, throws and resumption. A module with a single rule set needs no selection.

The edited `compare_scalars` skips impossible tag combinations and joins integer and floating results before storing a boolean. A known inline string or boolean also admits a guarded same-tag equality comparison. For inline strings the complete payload includes length and spelling mode. The name hint is irrelevant to equality. The fallback still performs language-specific conversion and hooks. Its [comparison service](../../crates/lumen-vm/src/managed/dynamic/arith.rs) writes a boolean, allowing the branch to read that flag directly. Equality against an empty value needs the frontend's strict or loose rules, and numeric truth needs the correct handling of NaN and signed zero. A useful negative case is a non-boolean hook result whose truth differs from a nonzero raw payload.

### Status edges after frame maintenance

The [copy, clear and load services](../../crates/lumen-vm/src/managed/dynamic/arith.rs) each end in `Ok(())`. The [service wrapper](../../crates/lumen-vm/src/managed/dynamic.rs) rejects a null context, while [the internal activation entry](../../crates/lumen-vm/src/managed/dynamic/call.rs) passes a live context and its register base. Direct-call cleanup already ignores the clear result. The new `Service::always_ok` makes the guarantee explicit under the valid-body contract. Generated internal code keeps the call, applicable rules and invalidation of known values. Only the comparison and failure edge are elided.

The [ABI effect table](../../crates/lumen-vm/src/aot_abi/dynamic.rs) marks these operations as potentially destroying values and invoking callbacks. In particular, its `PURE` mask includes a write. Neither the absence of `THROW` nor the presence of a read implies LLVM `readonly`, `memory(none)`, `nounwind` or a successful status. Retain all error paths for other services, including arithmetic, constructors, accessors and suspended calls. Exercise a failing operation immediately after an audited service inside a catch handler.

## Large static data in Studio and the scene

The actual Studio entry at `isolated/studio.none.ll` has 272,732,965 bytes, 932 bodies, 947 definitions, 372,008 conditional branches and 238,896 service sites. Its SHA-256 starts with `dfea9c1970accc6f`. Unnamed body 88, `lumen_local_135266392` at line 228,102, accounts for **136,734 service sites**, including **114,675 of the module's 124,006 loads**. The report attributes 4,000 object and 2,049 list constructions to that body. These are counts in the Studio module. Body IDs are module-local, so looking up this ID in the simulation gives a different body.

### A removable guard before cold loads

At Studio IR line 229,216 the code computes the destination address, reads its tag, compares it with `REF` and widens the result. The next instruction unconditionally calls `lumen_d1_load` on that destination. The comparison result is unused. Within this one definition I matched **81,740** such sequences, requiring the byte offset to equal 16 times the register number in the following call. Their four instructions per site occupy **13,280,998 bytes** of unoptimized text before any renumbering. The analogous simulation body 133 has 324 matches. LLVM may already eliminate the unused work in its optimized path, so the first benefits to measure are compiler work and memory.

The cause in the Isolated snapshot is that `Lower::load` builds `self.plain(dst)` before `fast` selects its service-only cold path. A subsequent [source edit](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) passes a closure to `fast` and builds the guard only after the cold check. This also covers `next_of_range` and `Negate`. The cold load keeps its service, pool entry, invalidation and resulting tag.

In the v2 Studio `none` dump, body 88 has no such `icmp ult i32` test against 16 immediately before any of the 2,007 remaining direct loads. The same definition previously had 114,675 load sites. There are 6,192 calls to the new loader handling 112,668 assignments. Its first call populates 18 consecutive registers beginning with register 1265, and the original `lumen_d1_new` then constructs nine fields. Module-wide load sites fell from 124,006 to 11,339, including the one site in the loader. These changes establish the elimination of the redundant sequences in this body. Compile time and peak memory still require separate measurements.

### Follow-up code review of constant runs

The [constant-run lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body/literals.rs) was added after the measured Isolated dumps. It targets runs of at least four consecutive `Const` instructions in a cold region. The destination registers must be consecutive, the handler state and rule set must match and the run cannot consume an internal block entry or a lexical loop head. The existing proof of an uncounted destination takes priority over batching so that direct stores remain available. On fallthrough, loop-cleanup decisions use the final instruction of the run as their source.

The compiler places the ordered 32-bit pool indices in one private [byte literal](../../crates/lumen-llvm/src/link.rs) per participating function. Each run passes a pointer to its first index, first register and count to a module-local helper shared by the callers. In the [program builder](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/program.rs) this helper is separate from the 599 or 932 program callbacks. It takes context, register base and data as native pointers at the LLVM boundary. It reads four unaligned bytes in little-endian order for each pool index. The [existing pool encoder](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/image.rs) still collects names and native feature requirements.

For each destination the helper invokes the existing `lumen_d1_load` in order. The runtime clones the constant and replaces the register before releasing its previous value. The optimization relies on `Service::Load` always succeeding in a valid frame. It keeps reference-count changes and leaves the original container construction instructions in place. The helper adds a loop, so one static load-service site may represent thousands of executions. Use [the inspector's](inspect_ir.py) `literal_runs` and `literal_slots` alongside service sites. Do not conclude that a drop in those sites saves the same number of runtime calls.

The helper's source-level regression case checks order, repeated indices, high bits, and an unaligned address. The dispatch case checks zero, single, paired and large sets of resume sites, including raised IDs and out-of-range values. For an end-to-end check, exercise a large initializer with two distinct runs sharing a literal, a branch into the middle of otherwise consecutive assignments, a handler transition, and a reused slot initially holding a counted value. Compare execution, object data and the mapping of indices to destinations. [Integration and validation](validation.md) records the actual runs. This review did not execute those tests.

### Further work on representing large constants as data

Two generated sections account for most source bytes. In the inspected scene bundle the `.ember/atlas.json` section contains 392,151 bytes and the `.ember/shadows.json` section 3,051,543 bytes, counting lines from each source marker to the next marker and excluding line endings. Large strings contribute to this size. They do not generate one instruction per character.

I separately walked the source JSON files, counting each nonempty array whose elements were all JSON numbers. Boolean values were excluded. The chunk count sums `ceil(length / 64)` over those arrays, matching the [JS frontend's list limit](../../crates/lumen-js/src/ir/expr.rs). These are input counts before bundler export selection or compiler optimization.

| Metadata file | File bytes | Numeric arrays | Elements | Chunks | Elements in arrays of length at least 8 |
|---|---:|---:|---:|---:|---:|
| `atlas.json` | 382,325 | 841 | 4,598 | 856 | 1,024 |
| `shadows.json` | 2,995,246 | 914 | 57,012 | 1,424 | 56,964 |

A general way to shrink initialization code is to represent long runs of immutable literal elements as data, then construct a fresh list at the point of evaluation. Today the frontend materializes individual registers and emits `New` followed by `Append` for further chunks. A first implementation can restrict the optimization to closed runs of scalars with no intermediate branch target, handler boundary, implicit call, visible register or use after construction. Preserve old register drops and source order. Holes, spreads, nested mutable values, computed keys and user callbacks need explicit semantics or the original path.

The [image pool](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/image.rs) already deduplicates serialized records. [Image loading](../../crates/lumen-vm/src/managed/dynamic/image.rs) creates composite constants once. Simply loading a `Const::List` would share its identity. Copy the immutable element sequence into a new mutable list using the existing [list services](../../crates/lumen-vm/src/managed/dynamic/table/services.rs). Verify that two evaluations can mutate independently. Quantify the cost of retaining a template in the GC heap, including low-memory failure cases, before adopting this representation. An alternative is batching adjacent scalar assignments while preserving each destination's release in program order. This can leave `New` and `Append` unchanged.

The ordinary runtime has a smaller, independent improvement. `Regs::list` receives the exact count and at the starting revision calls `Context::push` with a fallible reservation for each element. The working tree reserves the count once with the existing fallible helper and extends with cloned register values. This applies to all callers of `Regs::list`. Check the zero-count case and the runtime's exhaustion status.

## What to measure next

### Resume dispatch on ordinary entry

The Isolated source builds a chain of equality branches against the resume argument, including separate IDs for raised continuations. An ordinary call with argument zero goes through the entire chain. In unoptimized IR, 443 of 599 simulation bodies contain **5,509 entry comparisons** in total. In Studio, 711 of 932 bodies contain **12,525**. The simulation `speed` dump still has 200 consecutive checks in `orderUnits`, 120 in `grid`, 84 in `tick` and 36 in `shortestPath`. The unoptimized Studio `draw` at body 918 has 144.

A subsequent [source edit](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) uses the existing [branch table](../../crates/lumen-codegen/src/builder.rs) for multiple resume sites, which [LLVM lowering](../../crates/lumen-llvm/src/lower.rs) emits as a switch. For resume IDs numbered from one, a 32-bit rotate-left by one followed by wrapping subtraction of two maps ordinary and raised resume IDs to adjacent table indices. The high bit selects the raised entry. Absent handlers and out-of-range indices dispatch to the current fresh-entry target, including IDs zero and `0x80000000`. Rule selection precedes dispatch. A single resume site retains direct comparisons. The [v2 inspection](#what-changed-in-the-ir) confirms the switch in four simulation functions. Measure entry-path instructions and branches in machine code because a textual count of `br i1` omits switch instructions.

### Remaining guards and control flow

In the Isolated simulation at `speed`, **203** conditional branches test a literal boolean, 134 true and 69 false. All occur in 44 of the 53 bodies above the full-optimization cutoff. A bounded simplification of constant branches and unreachable blocks is worth evaluating before increasing the cutoff. Compare kept paths, compile time and memory on the large Studio initializer as well as `grid` and `tick`.

Check that the [scalar copy paths](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs) preserve auxiliary name hints. In the Isolated snapshot their tag range `[BOOL, REF)` accepts inline text and native values as well as numbers, and some writes rebuild the head with zero auxiliary bits. Retain the full head where the name hint still matters. For text, use the [runtime's equality rules](../../crates/lumen-vm/src/managed/dynamic/arith.rs) and keep lexical ordering distinct from integer payload ordering.

| Candidate | Mechanism and constraints | Decision metric |
|---|---|---|
| Frame alignment | In the baseline 649,678 of 668,906 loads and stores carry `align 1`, including many outside the frame. The [private ABI](../../crates/lumen-llvm/src/abi.rs) takes pointer indices, losing the alignment lower bound for `*mut Word`. Propagate only a guarantee established by the target runtime for the register base. The service contract mentions eight bytes but `Word` uses `repr(C)`. The host Rust layout cannot justify eight-byte alignment for every cross target. Keep opaque handles conservative. | Count aligned loads and stores specifically rooted at argument 1, inspect target assembly on a strict-alignment machine and check cross-target behavior. |
| Cold branch layout | [Shared SSA](../../crates/lumen-codegen/src/builder.rs) can mark cold blocks. The baseline LLVM conditional branch builder omits this information. Carry explicit hints only when exactly one successor is cold and verify the direction. A generic guard miss can be common on a polymorphic site. | Compare hot-path fallthrough, branch misses and instruction-cache cost with representative input. |
| Large-function policy | Record the pre-pass block count, instruction count and loop presence per body. Try a bounded CFG cleanup on medium-sized bodies before classifying them. Retain the compile-time safeguard for massive initialization code. | Compare peak memory, compile time, object text bytes and warmed execution by function. Include bodies immediately above and below both thresholds. |
| Module registration | The generated open entry performs a checked call per body. A compact, target-native table could reuse [checked callback declarations](../../crates/lumen-llvm/src/contract.rs) and the existing [constant table builder](../../crates/lumen-llvm/src/lib.rs). Preserve registration order, target pointer width and first-error return. | Measure startup text, relocation bytes, link cost and open time. This does not optimize the tick loop. |

### Check pointer widths before using the portable dump on a 32-bit target

The clean dump calls a body indirectly at line 8,610 as `call i32 %173(i64 %6, i64 %137, i32 0)`. The callback definition at line 9,067 takes `(ptr, ptr, i32)`. [Direct helpers](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/direct.rs) use a shared signature with integer address carriers. [LLVM lowering](../../crates/lumen-llvm/src/lower.rs) uses a default ABI for indirect calls, losing the pointer positions provided when registering a body. Also, the first field of [Context](../../crates/lumen-vm/src/managed.rs) is a native pointer read as `i64` in the clean IR, for example at line 8,413. On a 32-bit target its width differs from the explicitly 64-bit addresses inside [CallStack](../../crates/lumen-vm/src/aot_abi/dynamic.rs).

Verify that indirect signatures retain pointer metadata and that the context's stack field and its loads agree on width and byte order. A target-aware pointer load or an explicit fixed-width carrier would address the latter. Inspect both caller and callee on a 32-bit target and run a nested direct call there. This is a portability risk identified by inspection. The host dump alone cannot establish a failure on any specific target.

## Correctness and acceptance

The older game benchmark records a `grid` failure with argument 1 reported as a number where a table was expected. One concrete candidate is `homes.push(...free.slice(0, beds))` in `src/simulation/pathfinding/grid.ts`. [The frontend](../../crates/lumen-js/src/ir/expr.rs) lowers spread calls through `ApplyWithReceiver`. [The runtime](../../crates/lumen-vm/src/managed/dynamic/library.rs) prepends the receiver when `wants_receiver` accepts it. The working tree already had a change recognizing `NATIVE_METHOD` in that check. The original error text alone does not identify the failing call. Verify a native spread method, an ordinary function, a bound method and a replaced method. The existing [spread fixture](../../examples/console-gc/programs/javascript/spread_rest.js) exercises spreads and a non-spread push separately.

For each candidate, compare identical inputs and target flags. Record the compiler and runtime revisions with local edits, LLVM version, program hashes, runtime features, definition and service-site counts, object section sizes and link result. Compare both complete parsed game states with Node, plus scene entity and engine-call counts. Exclude the timing object from equality checks. Count only linked standalone executions and separate failures from timings. Run benchmarks only after equality, with fresh processes and interleaved order. No independent build, tests or timing runs were launched for this review. The integration owner controls validation.
