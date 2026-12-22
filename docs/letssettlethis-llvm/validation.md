# Let's Settle This on LLVM | Integration review

## What the inputs mean

The project is at `D:\Sources\letssettlethis`, revision `ff35fb129b14d78ffbb224547ea4b28d9ad7b4a0`. The engine submodule is at `491e3262775e9f605da2b279a122fdbd58f4c278`. The project has an additional local `tools/lumen-bench.mjs` harness. The source checkout and game files were left in place. The three copies under Lumen's ignored `target/lst-llvm` were checked against fresh esbuild output. All three matched byte for byte.

| Input under the game root | Copy | SHA-256 |
| --- | --- | --- |
| `.ember/village.js` | `studio.js` | `f99f19be589c5cd57fa2d44883a1e4d5aedb2f5237c4af0101e480f8861c73d4` |
| `.ember/perf/village.js` | `village.js` | `7c7dceff6c1d7c959a3e7f1632fe2f8352a6552e913b839d0e30f7776b23503d` |
| `.ember/perf/scene.js` | `scene.js` | `cedf646d9307beae5505feebb0d0d136438ee7fb357af8e49b5e0aa3527a60b7` |

The first entry is the JavaScript selected by `LetsSettleThis.emproj`. Its input is `src/studio.ts` bundled as an ES2020 IIFE. The launcher must supply the global Ember API. The second runs two real simulations, each with 50 warm-up ticks followed by 300 measured ticks. The third adds a first draw, 10 warm-up frames and 60 further frames. Its test double counts engine calls and entities. It does not render pixels. Neither headless workload exercises the native Ember adapters.

The harness writes two lines. Compare the entire second line after JSON parsing, including both states and the scene counters. The timing harness also checks the exact serialized line, preserving property order and every byte of the JSON text. Ignore the first line for correctness because it contains elapsed times. A nonzero process status, missing output, different values or interpreter execution invalidates a standalone timing. A matching final state alone cannot establish intermediate frame correctness.

## Separating the compiler from the runtime

The starting revision was `16c2687e1f76d6ca623c68343160a3d435214ad2`. These names refer to directories under `target/lst-llvm`. They distinguish layers of work that were present on the same PC.

* **Head** is the existing JS + LLVM compiler and hosted driver archive from the game's prior comparison. The compiler SHA-256 starts with `dfe9b86058c28a5e`. Its simulation IR is the source for the three independent baseline reviews.
* **Before** is a private source snapshot of that revision with the local edits that preceded this review. In particular, JS increment lowering already omits a conversion when the previous value is unused. The runtime already recognizes the native method flag in `wants_receiver`. Comparing directly with Head would give the new optimizer credit for both changes.
* **Isolated** contains the first group of changes in this review applied to Before. It excludes concurrent work on packed typed-array views and changes in the JS rules. The first controlled comparison and the independent line references use these exact dumps.
* **Keyed** adds only `Rules::NUMERIC_KEYS_UNIFY` to Isolated, matching the concurrent JS frontend fix in the working tree. Its village object has the same size as Isolated. The two modules have different rule bits.
* **V2** includes the JavaScript key rule, compact initializer runs, continuation switches, complete scalar transfers, mixed typed bounds, corrected entry facts and the subsequent receiver and binding changes. The executable was tested with both the Keyed archive and its own rebuilt archive.
* **Basekeys** uses the Before compiler plus the numeric-key fix. For the timing baseline, **basekeys-on-basekeys** links its objects against the corresponding runtime with the compact collector correction. The shorter label **basekeys** on a linked program means that object linked against the V2 runtime. The distinction separates code generation from runtime changes.
* **After** is an intermediate build of the shared checkout. Its village translation had 602 native functions compared with 599 in the isolated comparison. It is unsuitable for attributing changes to one optimization.

The snapshots used distinct compiler output directories. A trial reuse of a build directory from a different source tree produced a depfile pointing at the old tree. That compiler was discarded. The checks below use the rebuilt compiler whose depfile references the intended sources.

### First comparison

The columns use the same village input and the same optimization level within each row. COFF section sizes exclude relocations and other sections. The IR inspector counts direct service sites even when the branch to a service is rare.

| Village measurement | Before | Isolated |
| --- | ---: | ---: |
| LLVM bytes, none | 118,523,380 | 98,167,383 |
| Conditional branches, none | 191,699 | 150,919 |
| Direct service sites, none | 49,747 | 47,155 |
| Load / test / increment sites, none | 6,956 / 2,252 / 274 | 5,727 / 1,274 / 200 |
| Bodies above 1,500 LLVM blocks, none | 62 | 53 |
| LLVM bytes, speed | 94,019,498 | 77,747,950 |
| Conditional branches, speed | 185,308 | 145,639 |
| Direct service sites, speed | 49,984 | 47,694 |
| Object bytes, speed | 8,558,405 | 7,253,931 |
| Object `.text` bytes, speed | 6,643,867 | 5,385,467 |

This comparison establishes a code size reduction. Both original rule sets failed the same path search. Their failed runs provide no usable timings. The [backend review](backend.md) covers the increase in optimized `shape` sites and the [bindings review](bindings.md) explains why the object-site count stayed constant.

The Isolated Studio entry compiled into 932 native functions. Its unoptimized and speed dumps were 272,732,965 and 205,845,264 bytes. The x64 object was 25,541,548 bytes including 17,861,131 bytes of `.text`. The hosted driver linked successfully and reached `startStudio` before reporting `ReferenceError: ember is not defined`. The driver supplies neither an Ember window nor an engine API. No game audio or real renderer was started.

### Runtime failures investigated

The original executable failure reported in the game's local benchmark was a type error in `grid`. A separate [probe](probe.js) exercises conversions, aliasing and then the calls `a.push(...items)` and `m.set(...entries)`. On Head it printed the same first three lines as Node, then failed with status 1 before the spread result. The diagnostic included `["1", "table", "number", ""]`. In `ApplyWithReceiver`, dropping the receiver passes the first number as the target collection. The diagnostic alone cannot identify which operation failed inside the original game.

Relinking the same older probe object against a runtime with the native receiver fix allowed the spread operations to complete. The trace for the subsequent strict write is an expected, caught error. The extended probe checks the observable result and the value of the frozen field.

The village then reached the compact collector's unsupported guarded-edge path. The collector now keeps reachable weak containers, follows guarded values only when the guard is live, and revisits unresolved guards to a fixed point. It reuses collection scratch space. The [collector tests](../../crates/lumen-vm/src/collect/compact/tests.rs) compare whole and stepped collection with the general collector, including a value pointing back to its own guard and a later edge that makes the guard live. This fix is in the runtime and applies independently of the object.

After that fix, both Before and Isolated reported `No route to destination`. Diagnostic copies of the search had the same start, tile 8681, and all 12 penalties as Node. The start itself was a destination with penalty zero. A smaller search succeeded with a direct comparison, but failed with the same destination in a `Map`. The heap queue read an integer word from an `Int32Array`, and the map had been populated with doubles. With the shared JS numeric-key rule alone, the three smaller paths matched byte for byte. The complete Keyed village executable then exited successfully with both parsed states equal to Node. The Node reference hash after serializing the parsed states is `3726d5ef813b3ab63f2b76bd392e090602d3ffc3c284fd98fb2cec07abb14af5`.

### Second comparison

The second pass targets control flow and the large blocks of game data. Every function in the original JavaScript bundle is still registered. The extra local constant loader is private to the object. Its calls do not require a change to the runtime ABI.

| V2 measurement | Village | Scene | Studio |
| --- | ---: | ---: | ---: |
| Registered functions | 599 | 921 | 932 |
| LLVM bytes, none | 97,218,412 | 240,291,647 | 249,777,995 |
| Conditional branches, none | 145,779 | 345,258 | 360,070 |
| Direct service sites, none | 46,372 | 121,678 | 126,295 |
| Runs of constant assignments | 163 | 6,188 | 6,192 |
| Assignments in the runs | 815 | 112,650 | 112,668 |
| LLVM bytes, speed | 77,102,749 | 189,452,607 | 197,027,881 |
| Conditional branches, speed | 142,408 | 335,964 | 350,139 |
| Direct service sites, speed | 46,871 | 121,638 | 126,087 |
| Object bytes, speed | 7,154,159 | 20,301,696 | 20,969,368 |
| Object `.text` bytes, speed | 5,225,131 | 13,189,627 | 13,692,715 |

Studio's `.text` shrank by 4,168,416 bytes between Isolated and V2. The Studio executable still stops at the missing Ember global. Both the semantic probe and the first large independent probe matched Node line for line. The 29,314-byte output from the latter covers two evaluations with different branches. The original village states also matched. The first scene run with the default driver failed with resource status 2 and empty stdout. The limits belong to the driver, which defaults to 262,144 live objects and 256 heap chunks.

The first service count compared the Keyed and V2 village objects against the same Keyed runtime archive. Total calls fell from 66,835,768 to 66,208,423. The remaining V2 traffic included 13,745,427 indexed reads, 9,151,270 field reads and 8,950,029 comparisons. Just 379 of the 2,706,719 cleared words were uncounted. A change that skipped releases indiscriminately would have targeted the wrong operations. Numeric `x, y` pairs accounted for 746,180 of the 857,127 object creations at this boundary. These counts describe the two simulations together.

### A timing baseline that produces the correct games

The original reference run failed before it could return valid states. Both the corrected baseline and V2 completed with the same input bytes, target, link flags and per-workload limits. The corrected baseline also kept the earlier JS increment and receiver corrections. Its purpose is to isolate improvements on top of the fixes required to finish both simulations.

| Basekeys artifact | Village | Scene | Studio |
| --- | ---: | ---: | ---: |
| LLVM bytes, none | 118,523,384 | 343,891,664 | 355,000,880 |
| LLVM bytes, speed | 94,019,502 | 274,413,299 | 283,265,664 |
| Object bytes, speed | 8,558,405 | 30,437,639 | 31,213,373 |
| Object code bytes, speed | 6,643,867 | 22,826,891 | 23,443,403 |
| Calls to runtime services in unoptimized IR | 49,747 | 238,406 | 243,082 |
| Calls to runtime services in optimized IR | 49,984 | 237,765 | 242,266 |

Using the same V2 archive for both objects, executed service entries fell from 68,292,682 to 66,208,423 in the village and from 501,610,204 to 494,726,488 in the scene. The scene lost almost half its static service sites and just 1.37% of executed entries. In V2, `hash` alone accounts for 98,012,649 arithmetic calls and 56,007,228 method lookups. The first draw and the steady updates exercise very different amounts of this code.

| State line | Bytes | SHA-256 |
| --- | ---: | --- |
| Village | 2,913,302 | `3726d5ef813b3ab63f2b76bd392e090602d3ffc3c284fd98fb2cec07abb14af5` |
| Scene | 2,913,470 | `a6d7d5b64821e8d6ba3bebae88c564a45573664d4a06526fcc0cf0db5749eca8` |

Both variants include the complete serialized states of the player village and the independent production village. The scene state follows 70 additional update and draw calls. The mock engine reports 19,024 entities and 40,675 calls. This verifies the harness's observable outputs. It does not cover pixel equivalence, audio, actual frame presentation, or changes that cancel before those final snapshots.

The initial scene failure was reproduced with the original 256 chunks even at 1,048,576 live objects. Relinking exactly the same V2 object with 1,048,576 live objects and 1,024 chunks succeeded. All scene timings use those two settings. The village uses the original defaults. No shipped setting changed. The separately instrumented V2 heap recorded 2,740,166 allocations and eight polls for the village, 7,562,865 allocations and seven polls for the scene. Its peak slab counters were 3,866,624 and 9,764,864 bytes respectively. These counters do not measure total process memory.

### Separating record layout from generated code

The original numeric point can have a perfectly predictable layout and still take the slow path. In the first instrumented run, 746,180 numeric coordinate pairs reached object construction and **zero** received fixed slots. The common transition table had filled before those keys first appeared. A controlled relink of the same V2 object changed just the branching limit for the shared layout root from 32 to 128. Deeper transition limits and the total shape budget stayed in force.

| Village, 260 × 260 | V2 | Same V2 object, wider root | V3 compiler and runtime |
| --- | ---: | ---: | ---: |
| Object constructors | 857,127 | 857,127 | 857,127 |
| Numeric coordinate pairs with fixed slots | 0 | 746,180 | 746,180 |
| Field read service calls | 9,151,270 | 5,894,947 | 1,238,148 |
| Field write service calls | 13,246 | 3,700 | 3,700 |
| Method lookups through GetCalled | 3,977,755 | 3,977,057 | 135,035 |
| Comparisons through Compare | 8,950,029 | 8,950,029 | 50,751 |
| Native call service entries | 4,431,138 | 4,431,138 | 1,483,511 |
| All measured service entries | 66,208,423 | 62,941,856 | 34,722,804 |

Both the original and the relinked program produced the same complete serialized state as Node. The fixed-slot experiment isolates the impact of the layout budget. V3 combines that change with borrowed reads, checked scalar copies, comparisons and direct primitive calls. Object identity and allocation still matter. The number of constructors did not fall. The largest remaining contributor to service calls was `distances`, which accounted for about 15.6 million entries, including 7.98 million reads by index and 3.81 million iterator steps.

The isolated V3 run passed 154 selected tests, with 155 filtered out. Separate executables for the small probe, two large literal and control-flow probes, and the numeric conversion probe matched the Node output line by line. Every workload is a fresh process. One village run reported 1,207 / 291 / 1,255 ms across generation, construction and production. This preliminary observation is kept separate from the repeated timing series.

### Reproducing the reported slowdown

On 20 December at 02:21 UTC the first rotating series used Node v24.12.0 and each candidate's own runtime on a Ryzen 9 5900X. The exception is the deliberately relinked V2 object. The first run of each program warmed OS caches and was discarded. Each timed run then started a fresh process. One launch of every program constituted a round, with the starting program rotating across five rounds. All 30 outputs including warmups were checked against the original Node output. The states matched byte for byte and as parsed values. The machine was shared. Median whole-machine CPU use during each variant was 22–31%.

| Village, 260 × 260 | Generation | Construction | Production | Timed total | Total range | Process wall | Total ÷ Node |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Node | 72 | 17 | 30 | 120 | 113–141 | 257 | 1.00× |
| Corrected baseline | 1,545 | 344 | 1,268 | 3,161 | 3,093–3,882 | 4,442 | 26.34× |
| V2 | 1,504 | 359 | 1,311 | 3,112 | 3,033–4,006 | 4,435 | 25.93× |
| V2 with only the layout change | 1,451 | 305 | 1,080 | 2,836 | 2,668–2,980 | 4,060 | 23.63× |
| V3 | 997 | 243 | 739 | 1,952 | 1,944–2,029 | 2,861 | 16.27× |

All timings are milliseconds. The timed total is the median of the per-run sums. Individual phase medians need not add up to it. Wall time also covers startup, setup of the second village, warmup ticks, state serialization, output capture and teardown. The layout-only change reduced V2's median by 8.9%. The V3 batch reduced the corrected baseline median by 38.2%. Raw samples and executable hashes are in `target/lst-llvm/measure-village-basekeys-on-basekeys-v2-v2-on-shape-v3.json`.

The [raw five-round result](results/shape-village.json) includes the machine, Node version, bundle and executable hashes, medians, every timed sample and the reported CPU activity during that sample. The `node` input hash identifies the JavaScript bundle. The other input hashes identify the corresponding standalone executables. The state hash covers both game states, excluding the timing line.

### V4 typed access and cursor results

V4 integrated typed view access for ordinary dynamic instructions, borrowed private list cursors, direct scalar truth tests, integer-operand bitwise corrections and validation before constructing a shaped literal. The isolated run passed 181 targeted tests, with 155 filtered out. Five independent executable probes matched Node, including [mixed bitwise and iterator cases](bitmix.js). The actual native module signature test passed. The [vector program](vecmath.mjs) returned `[512,640,768,1,true]`. Using the registered name or the supplied signature produced identical pre-optimization IR for that program.

| Standalone runtime entries | V2 | V3 | V4 |
| --- | ---: | ---: | ---: |
| Village, all | 66,208,423 | 34,722,804 | 17,182,095 |
| Village, reads by index | 13,745,427 | 10,552,825 | 1,255,718 |
| Scene, all | 494,726,488 | 119,082,761 | 63,293,196 |
| Scene, reads by index | 37,297,260 | 33,191,361 | 2,057,671 |
| Scene, writes by index | 13,195,632 | 13,195,632 | 120,768 |

The V4 village and scene outputs and the corresponding counter and sampler replays all matched Node. The V4 village profile put 608 of 969 samples in the runtime and driver. In the V4 scene this fraction dropped to 1,953 of 4,215. The largest individual guest symbols were `hash` (396) and `noise` (170), alongside the three most frequent closure dispatch helpers (375 combined). Indexed reads fell substantially, while the scene still invoked the native call service 19,117,950 times.

The instrumented V4 scene recorded 39,264,357 service calls during the first draw, including 14,896,763 native calls and 8,454,335 clears. Sixty steady updates and draws issued another 3,376,623 service calls, led by 1,303,646 native calls and 621,023 method lookups. The rest were in generation (6,597,768), construction (1,277,778), production (4,239,627) and untimed work (8,537,043). An entry to a fast primitive can cost far less than one that allocates or dispatches guest code. The percentages of calls and of CPU samples measure different things.

### What sampling added

In a V2 village profile, 1,892 of 2,233 instruction samples fell in the runtime and driver. The busiest symbols included register assignment (4.4% of samples), property lookup (3.6%), prototype walks (3.5%), table borrowing (2.6%) and generic dispatch (2.2%). Both the simulator and serialization are inside this sample window. The Node village profile gave 9.5% to `grid`, 8.4% to collection and 8.0% to `distances`. The largest scene symbols in Node included `riverX` (9.6%), `highlandLayers` (7.5%) and `outline` (6.0%). The sampling intervals differ, so these fractions describe where time went within each run.

### V7 closures, native methods and field reads

The first version with guarded numeric closure calls, native math lowering and cached field inputs produced 8 specializations from 599 compiled functions in the village and 18 from 921 in the scene. The standalone speed executables, call counters, CPU samplers and independent numeric diagnostics each reproduced the original state lines. Both scene checks included 19,024 entities and 40,675 calls. The small programs `probe`, `stress`, `stress3`, `numeric`, `bitmix`, `guards` and the separate `records` case agreed with Node.

The first test run found duplicate specializations for a recursive function. A proven self-capture had been assigned a second signature. The corrected key reuses the ordinary one only for a proven self-reference. A separate regression checks that a mutable cell still requires a guard. The filtered VM suite then passed 202 tests with 155 filtered out. This command used `aot-dynamic-lowering,aot-bind`, two build jobs and one test thread.

| Service entries | V4 village | V7 village | V4 scene | V7 scene |
|---|---:|---:|---:|---:|
| Outside timing windows | 5,066,898 | 4,705,948 | 8,537,043 | 7,515,755 |
| Generation | 6,597,792 | 6,240,534 | 6,597,768 | 6,240,510 |
| Construction | 1,277,778 | 1,270,560 | 1,277,778 | 1,270,560 |
| Production | 4,239,627 | 4,230,158 | 4,239,627 | 4,230,158 |
| First draw | — | — | 39,264,357 | 26,167,514 |
| 60 updates and draws | — | — | 3,376,623 | 3,063,093 |
| **Process total** | **17,182,095** | **16,447,200** | **63,293,196** | **48,487,590** |

The scene's native call count fell from 19,117,950 to 5,407,404. But the unchanged simulation loops matter. The village still called `get_index` 1,255,718 times and `arith` 1,547,104 times. Scene register clearing still crossed the service boundary 11,147,029 times. Only five of 3,376 scene samples were inside the clear routine. Entry counts alone overstate the benefit of eliminating that call.

The [numeric counter](profile_twins.py) recorded 17,839,524 successful specialized returns in the scene, 16,886,497 in first draw. The corresponding village total was 804,177. Neither process reported a failed status *after* entering a specialized body. A guard may go straight to an ordinary body before entering one. These counts come from a separately instrumented copy of unoptimized LLVM IR. The speed object and the diagnostic used the same list of functions. The data does not time the diagnostic.

| Function in scene | Ordinary entries | Unboxed returns |
|---|---:|---:|
| `hash` | 52 | 14,001,755 |
| `at` | 10,385,489 | 0 |
| `mix` | 10,166,889 | 0 |
| `smooth` | 6,777,926 | 0 |
| `noise` | 3,388,963 | 0 |
| `height` | 3,129,197 | 0 |
| `limit` | 2,947,592 | 0 |
| `riverX` | 13 | 1,757,186 |
| `rotate` | 997,042 | 0 |
| `tileIndex` | 1,611 | 833,391 |

The sampler uses QPC timestamps and the program's existing wall clock calls to attribute CPU samples. Of 2,233 first-draw samples, 177 were in `noise`, 116 in `height`, 104 in `at` and 101 in a direct three-argument call helper. In the village, `distances` accounted for 42 of 249 production samples. Across that whole process 69 samples landed in the table pass counting edges and 34 in the table pass marking them. V7 files are under `target/lst-llvm/v7/<case>-{counters,samples,twins}/`. The uninstrumented V7 single runs summed to 1,500 ms for village and 12,110 ms for scene. These two observations are retained to explain why further changes were checked with rotating interleaved timing.

### V11 typed views, forwarded arguments and bounded list iteration

The filtered VM suite passed 234 tests with 160 filtered out. It used the V7 compiler features plus `aot-buffer,aot-bigint`. The console signature test, the JavaScript integer-result test and both host mock tests passed. The signed and named native module declarations produced identical unoptimized IR for the vector program. The linked standalone program returned `[512,640,768,1,true]`. The example exercises a genuine registered host type. The game's coordinate literals do not import that module.

Both original game states matched in the speed build, service profiler and CPU sampler. The first uninstrumented village run gave 578, 169 and 477 ms. The corresponding scene run gave 710, 199, 551, 6,436 and 513 ms. These are individual runs. The rotating comparisons below use independently timed repetitions.

| Runtime service entries | Village | Scene |
|---|---:|---:|
| Outside timing windows | 4,022,457 | 6,734,526 |
| Generation | 5,285,617 | 5,285,593 |
| Construction | 1,063,095 | 1,063,095 |
| Production | 3,359,145 | 3,359,145 |
| First draw | — | 24,735,632 |
| 60 updates and draws | — | 2,682,549 |
| **Process total** | **13,730,314** | **43,860,540** |

The sampler attributed 170 of 1,693 first-draw samples to `noise`. A three-argument direct call helper accounted for another 52 and `mix` for 47. The compiler emitted private numeric versions of `height` and `at` but rejected `noise` at a captured call. The grid loop still allocated 743,600 objects. V11 has 3,837,010 clear calls in village, 13,238,723 in scene. This is a regression in the number of clears against V7. The counters and samples distinguish the cost of clearing from the cost of allocating and copying values.

Of sixteen independent JavaScript programs, fourteen matched Node. The two failures were `viewkeys` and `viewfields`. Both exercised the JavaScript `in` operator, lowered to `HasAttribute`. An out-of-range element returned the value undefined, which the existence check counted as a property. A second probe observed a getter called during a membership test. The tests for the separate `Contains` operation did not catch this. The follow-up shares the descriptor check for both operations, and exercises the compiler's actual intrinsic path for views, own accessors and inherited accessors.

The separate entry and return counters recorded 6,680,204 ordinary entries and 808,134 specialized completions in village. In scene there were 38,782,831 ordinary entries and 31,358,480 specialized completions. No entered specialized function returned a failure status on either input. Guard misses can still take the ordinary path before entering one.

| Scene function | V7 ordinary | V11 ordinary | V11 specialized |
|---|---:|---:|---:|
| `at` | 10,385,489 | 12 | 10,385,477 |
| `height` | 3,129,197 | 6 | 3,129,191 |
| `hash` | 52 | 52 | 14,001,755 |
| `mix` | 10,166,889 | 10,166,889 | 0 |
| `smooth` | 6,777,926 | 6,777,926 | 0 |
| `noise` | 3,388,963 | 3,388,963 | 0 |

The first two rows show that borrowing a checked numeric view and passing it to a child function removed most ordinary entries for those helpers. The last three show why reducing the overhead of `hash` alone leaves much of the surrounding work in the general path.

### Six rotating village rounds through V11

The higher CPU load makes the absolute times here less stable than in the earlier [five-round run](#reproducing-the-reported-slowdown). Across this series the median timed total fell from 4,057 ms to 1,509 ms. The 2.69× improvement is the ratio of two medians in the same experiment. V11 took between 7.09 and 10.86 times as long as Node in the corresponding rounds. Each runtime ran once before timing and once in each of six rounds. All 49 state comparisons passed. [Individual timings and exact input hashes](results/through-v11-village.json) are included.

| Runtime | Generation | Construction | Production | Total | Observed totals | Process wall | Total ÷ Node | CPU busy |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 90.5 | 24.5 | 39 | 152.5 | 120–222 | 321 | 1.00× | 57.5% |
| Corrected baseline | 2,060.5 | 401 | 1,573 | 4,057 | 3,171–5,509 | 5,715 | 26.60× | 57.0% |
| V2 | 1,725.5 | 384.5 | 1,464 | 3,689.5 | 3,198–4,423 | 5,184 | 24.19× | 48.7% |
| V3 | 1,254.5 | 252 | 815.5 | 2,360 | 2,006–2,887 | 3,381 | 15.48× | 48.8% |
| V4 | 871 | 225.5 | 602.5 | 1,740 | 1,447–1,990 | 2,667.5 | 11.41× | 51.3% |
| V7 | 803.5 | 225 | 634 | 1,708 | 1,402–2,043 | 2,560.5 | 11.20× | 47.3% |
| V11 | 698.5 | 184.5 | 590.5 | 1,509 | 1,173–1,834 | 2,401.5 | 9.90× | 57.7% |

Durations are in milliseconds. Phase medians need not sum to the median of per-run totals. The process wall time includes startup, the other world, warm-up, serialization and writing the complete state. The CPU column gives the median busy fraction across all logical processors during execution. This run alone cannot resolve a small difference such as the one between V4 and V7.

### Five rotating scene rounds through V11

**Historical measurement.** The [additional validation](#v28-found-a-scene-discrepancy-beyond-the-saved-state) later exposed a rendering discrepancy. Retain the timing series as a diagnosis of the earlier compiler.

The original 19–27× range describes the simulation only. Adding the first scene draw increases the corrected baseline to 48.49× Node. The median for V11 is **4.80× faster than the corrected baseline** and **10.10× the Node time**. The first draw alone saved 25,446 ms between these two Lumen versions. The median first draw still takes 5,166 ms longer than Node. The gap for the subsequent 60 updates and draws is 375 ms. The engine is a counter, so these numbers cannot establish real frame rates.

| Runtime | Generation | Construction | Production | First draw | 60 frames | Total | Observed totals | Process wall | Total ÷ Node | CPU busy |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 85 | 23 | 34 | 573 | 31 | 737 | 713–1,025 | 979 | 1.00× | 44.6% |
| Corrected baseline | 1,752 | 420 | 1,408 | 31,185 | 1,084 | 35,734 | 32,403–52,345 | 38,040 | 48.49× | 56.7% |
| V2 | 2,492 | 546 | 2,366 | 33,534 | 1,007 | 39,874 | 31,542–48,273 | 42,933 | 54.10× | 70.2% |
| V4 | 985 | 216 | 646 | 11,246 | 588 | 13,996 | 11,323–15,101 | 15,593 | 18.99× | 64.8% |
| V7 | 766 | 199 | 654 | 6,902 | 483 | 9,051 | 8,248–10,393 | 10,277 | 12.28× | 52.4% |
| V11 | 739 | 173 | 498 | 5,739 | 406 | 7,441 | 6,966–8,428 | 8,531 | 10.10× | 55.5% |

All values except ratios and CPU activity are milliseconds. As in the village series, each column is the median of individual observations. All 36 executions matched the two complete serialized worlds and engine counts, including the six discarded warmups. V11 took 8.22–10.66× Node in paired rounds. V2 ran with the highest median background load, and the total ranges overlap the baseline. This run does not establish a regression for V2. See [all observations, bounds of the run and executable hashes](results/through-v11-scene.json).

### Profiling collection and external storage

I kept the V11 objects and changed only the linked archive. The experimental collector recounts live buffers when cumulative allocation reaches the previous threshold. It considers deferring collection only when both the live-object limit and the slab have headroom, with less than half the threshold in new debt. An outstanding borrow defeats the recount. Text stored directly in a value owns a separate reference-counted buffer, so its growth remains charged. An earlier test incorrectly expected that text to show up as a separate object in the heap walk. The corrected test and accounting distinguish the two storage types.

| Workload | V11 total | Experimental total | V11 collections | Experimental collections | Allocations on either build | Peak slab bytes on either build |
|---|---:|---:|---:|---:|---:|---:|
| [Village](results/v11-pacing-village.json) | 1,219 ms | 1,172 ms | 7 | 5 | 1,915,798 | 3,866,624 |
| [Scene](results/v11-pacing-scene.json) | 8,638 ms | 8,136 ms | 6 | 5 | 6,723,662 | 9,764,864 |

All 237 selected Rust tests passed. Each timing series had 18 state comparisons, including three discarded warmups. The four additional observation builds matched their respective Node states. Counts come from those runs with metrics enabled. Timings come from the normal archives. Both versions recorded 53,195 live objects after village and 112,630 after scene.

The change saved one collection during production on both workloads and another outside the village timers. **Both scene builds still made four collection calls during first draw.** The 498 ms change in median first draw cannot be explained by removing a collection there. The experiment also increased the 60-frame median from 473 to 513 ms. These measurements warrant another check under controlled load before changing collection policy.

The profiler now tests the calculation of work outside the clock windows. The initial breakdown tried to read the number of polls from a partly constructed row. The original snapshots were intact. Reprocessing them after the fix accounted for every allocation and poll.

### V15 measured execution of specialized calls

The isolated VM batch passed 252 tests with 160 filtered out. Earlier failed checks had treated a retained text buffer as a GC edge and expected a single-value intrinsic to leave the multi-result pack populated. The revised tests use actual child tables for edge tracing and independently exercise both the range dispatcher and its single-value caller.

The two earlier typed-array membership failures now match Node. Of 22 standalone JavaScript probes including the three stress and smoke programs, 21 matched. The remaining [membership probe](presence.js) exposed a separate problem. `Object.hasOwn` returned false for an ordinary object's own accessor. The getter correctly remained uncalled. The V16 source separates raw value lookup from the presence of a descriptor and checks both. The registered native signature test passed, name-only and signature-aware vector IR were byte identical, and the native result was `[512,640,768,1,true]`. This verifies the actual registration path. It supplies no evidence of direct generated calls based on the binding signature.

The ordinary executable, service counters and CPU profiler each matched the full Node state for both workloads. The scene diagnostic also matched, including the 19,024 entities and 40,675 simulated calls. These single executions took 539/139/442 ms in village and 519/138/368/3,988/379 ms in scene, ordered as generation, construction, production, first draw, then the batch of 60 frames. Use the rotating comparisons for relative speed.

| Measured quantity | V11 | V15 |
|---|---:|---:|
| Village services | 13,730,314 | 10,378,765 |
| Scene services | 43,860,540 | 30,194,600 |
| Scene register clears | 13,238,723 | 3,937,017 |
| Scene object literals | 4,397,469 | 3,398,252 |
| Scene numeric x/y literals | 4,143,697 | 3,145,911 |
| Scene native calls via service | 3,950,449 | 3,950,449 |
| Village object file, bytes | 6,701,579 | 7,005,395 |
| Scene object file, bytes | 19,226,945 | 19,981,851 |

The instrumented scene module counted 59,150,734 successful scalar returns and zero failures after entry. This includes nested calls. It excludes any attempt stopped by an entry guard. The original body still ran 10,990,577 times across all functions. The following counts are from the diagnostic compilation of the LLVM dump. The optimized object is sampled separately.

| Function | V11 ordinary | V11 scalar | V15 ordinary | V15 scalar |
|---|---:|---:|---:|---:|
| `mix` (883) | 10,166,889 | 0 | 3 | 10,166,886 |
| `smooth` | 6,777,926 | 0 | 2 | 6,777,924 |
| `noise` | 3,388,963 | 0 | 16 | 3,388,947 |
| `limit` | 2,947,592 | 0 | 8 | 2,947,584 |
| `rotate` | 997,042 | 0 | 2 | 997,040 |
| `inside` | 746,050 | 0 | 13 | 746,037 |
| `walkable` | 1,001,070 | 0 | 1,001,070 | 0 |
| `unproject` | 937,166 | 0 | 937,166 | 0 |
| `canWalk` | 743,600 | 0 | 743,600 | 0 |

Of 2,276 scene self samples, 1,247 were in runtime or driver code, 776 in ordinary compiled functions, 163 in generated helpers, 71 in specialized functions and 19 outside the image. First draw included 71 samples in `grow`, 61 in `terrainLight` and 60 in `unprojectGround`. Stack estimates during the same window attributed helpers and runtime code to `terrainLight`, `piece`, `dab`, `unproject` and `heights`. Leave these estimates separate from exact service counts. The remaining work includes 1,599,111 text-unit method lookups and calls, 1,042,306 map reads and 1,776,441 field requests for `length`.

### V18 frame, closure and record results

The combined dynamic, collection and IR test selection passed **277 tests** with 160 filtered. The first run exposed a stale expectation that replacing an untyped parameter always imports the constant loader. Scalar stores now release the previous owner directly. A second check for the absence of the clear service was too broad because frame cleanup can import it independently. The [lifetime probe](life.js) also ran the replacement and cleanup paths. The registered vector executable returned `[512,640,768,1,true]`. Compiling with only the module name and adding its full signature still produced identical unoptimized IR.

Both pinned games produced exactly the Node output for their complete state lines in the standard build, the service counter build and the CPU sampler. The scene included 19,024 entities and 40,675 calls. The ordinary village run took 516, 143 and 398 ms in phase order. The ordinary scene run took 500, 137, 395, 3,485 and 346 ms. Treat these as individual verification runs only.

| Dynamic services | V15 | V18 |
| --- | ---: | ---: |
| Village | 10,378,765 | 8,514,800 |
| Scene | 30,194,600 | 27,505,795 |

The scene CPU sample contained 2,120 observations, with 1,169 in the runtime and driver, 625 in generated guest functions, 238 in their helpers, 65 in specialized bodies and 23 elsewhere. The slot-copy helper led with 91 samples. The scene still made 3,572,178 allocation-service calls. In the simulation, a name match between the unrelated function `world` and the field `s.world` prevented the load from being treated as a possible data record. Both versions of the call to `canWalk` then failed analysis at the read of `tiles`. This is a reason to guard the actual field type even if a spelling suggests a method.

Of 28 standalone JavaScript probes, 27 matched, including the accessor-presence correction, callbacks, borrowed reads and capture cases. The new [record argument probe](pack.js) found an output difference when converting a value changes a global call target. It expected 30 and got JSON `null`. The game-state checks do not cover that behavior. [Coercion order](coercion-order.js) isolates conversion counts, return values and evaluation order for comparison with the older compiler.

### V20 and V24 comparisons

The [V18 profile](results/v18-profiles.json) and [V20 profile](results/v20-profiles.json) combine the hashes of the object, workload and game-state line with diagnostic output. A profiler run rechecks the full state independently. Each file also lists which small programs failed to match Node. Counts at function entries and returns come from the separate unoptimized instrumented object.

| Pinned 260-square map | V18 | V20 | V24 |
| --- | ---: | ---: | ---: |
| Selected Rust tests passed | 277 | 283 | 291 |
| JavaScript programs matching Node | 27/28 | 26/31 | 34/35 |
| Runtime service calls in village | 8,514,800 | 8,294,829 | 8,287,758 |
| Runtime service calls in scene | 27,505,795 | 27,228,547 | 35,399,312 |
| Numeric x/y allocations in village | 745,434 | 745,434 | 745,434 |

**V20.** The current shape of an object operand can override a speculative method-name hint. V18 stopped using the specialized `walkable` after 16 failures. It completed 398 specialized calls and ran 1,000,672 ordinary calls. V20 retried after cooling down. Its village trace shows 950,466 completions and 51,120 unsuccessful attempts. The newly specialized `canWalk` completed 710,538 times and fell back 33,061 times, with 33,062 ordinary entries including the initial warmup. These counts include nested calls, which can run again if an enclosing guard fails.

In the scene bundle the same `canWalk` received 743,600 ordinary calls and no specialized calls. The compiler reached its 512-entry limit while considering the larger set of callers. Failed requests consume entries too. The log shows rejection at the nested call to `inside`. This suggests scaling the analysis budget with module size and recording the number of refused requests.

The V20 standard, counter, sampled and instrumented game outputs passed. The ordinary verification run produced 493, 134, 388 ms for village and 512, 170, 439, 3,678, 301 ms for scene. The native vector program returned `[512,640,768,1,true]`. Five smaller programs prevented accepting V20 as a general fix. A global JavaScript arithmetic hook had an implicit receiver slot. Filling it with the opcode shifted both arguments. That could invoke another conversion on the left operand in the opcode expression, eventually overflowing the stack.

**V24.** Routing the global arithmetic hooks through the free-callback adapter restored all five failing tests. This includes [conversion order](coercion-order.js), [primitive hints and throws](primitive-hints.js), [replacement during argument evaluation](pack.js), [loop coercion](loopaudit.js) and [forwarded inputs](forward.js). A different [callback test](live-items.js) found that a typed array visited an old copy of its elements. Writes to its backing store through another view should affect the very next visit. The list algorithm received a snapshot from the typed-array adapter before its live-read logic could run.

Both regular game outputs matched Node. The verification runs took 529, 137, 451 ms and 536, 147, 446, 4,619, 356 ms respectively. The scene arithmetic service count rose from 3,298,564 to 11,477,033, including 4,438,633 in `height` and 3,181,682 in `noise`. A pre-copy call plan could move the specialization to an instruction the typed loop skipped. The compiler also emitted a `canWalk` specialization accepting two scalar columns while village still allocated 745,434 numeric x/y pairs. The follow-up must exercise the call inside the typed loop, write its machine values back before guards, and reload every overwritten value on the continuation. Compare the next profile before drawing any conclusion about performance.

### V26 measured allocation removal

The [V24 profile](results/v24-profiles.json) shows that the scene version of `height` went from 3,129,191 specialized completions in V20 to 33,221 in V24. The count for `noise` fell from 3,388,947 to 207,280. The [V26 profile](results/v26-profiles.json) shows the original counts restored. The larger analysis budget considered 644 variants for the scene, emitted 74 and refused one request. The village considered 371, emitted 42 and refused none. The per-function limit still applies.

The typed loop now writes live machine values to the frame before attempting the same guarded call as the ordinary body. On success it discards the old values of every destination written by the combined operation. On failure it runs the original instructions from the beginning. Escaping results have a separate path that constructs a new object with the original field names in order. A successful child call skips the allocation only when the caller can consume the fields and every alias is dead.

| Observation | V24 | V26 |
| --- | ---: | ---: |
| Village numeric x/y objects | 745,434 | 31,709 |
| Village specialized `canWalk` completions | 0 | 713,725 |
| Village runtime service calls | 8,287,758 | 6,850,897 |
| Scene runtime service calls | 35,399,312 | 23,667,555 |
| Scene ordinary `height` entries | 3,095,976 | 6 |
| Scene ordinary `noise` entries | 3,181,683 | 16 |
| Scene specialized `groundShade` completions | 0 | 154,667 |

The reduction of 713,725 numeric pairs in the village equals the number of successful `canWalk` projections. The same change helped the scene, but it still allocated 2,063,725 numeric pairs. The ordinary `unprojectGround` function created 797,710 objects. Its callers `fog` and `terrainLight` created 480,249 and 316,970 respectively. The important next question is whether a packed read from an identity map and private updates of the projected fields can stay in a single computation. The runtime cannot assume that an arbitrary `get` method is a map lookup.

All 299 selected Rust tests passed. The two standard game states and the two sets of diagnostic executions passed, including the exact scene counters. The vector fixture returned `[512,640,768,1,true]`. The regular verification runs measured 442, 133, 370 ms for village and 424, 124, 314, 2,763, 276 ms for scene. Of 39 smaller probes, 38 matched Node. Aliased writes and immediate map conversion now worked. [Shrinking a resizable buffer during a callback](callback-views.js) exposed a separate error. The JavaScript constructor ignored the maximum and handed the runtime a fixed-length buffer. Reducing the byte count made the entire view invalid, including the valid second element.

### V27 binding measurements

The [native binding comparison](bindings.md#native-records-measured-with-two-runtime-archives) used exactly the same `vecmath` object with each runtime. Six measured pairs after a discarded warmup reduced median time for 150,000 `dot` calls through an inherited field from 287.5 to 49 ms, and through an accessor from 302.5 to 62.5 ms. The two ordinary game objects also matched Node when linked with the V27 native archive. Single verification runs measured 473, 138, 369 ms for village and 456, 130, 344, 3,134, 301 ms for scene. The [V27 receipt](results/v27-profiles.json) includes the raw vector timings and both state hashes.

### V28 found a scene discrepancy beyond the saved state

The normal runs passed the byte and structure comparisons. In a separate diagnostic run, six checkpoints per simulation and the final state graph also passed. The village graph visited 289,091 values in 32 arrays and 51,256 records. The scene graph visited 289,102 values in 33 arrays and 51,257 records. Both recorded an empty exceptions list. The three extra scene checkpoints matched at first draw, frame 10 and frame 70.

The scene still failed the **lookup table check**. Some arithmetic in coverage and lighting had unexpectedly received undefined values. Four top-level calls to a typed array's `from` method used an ordinary object containing only `length` plus an index mapper. The runtime enumerated the value of the one property instead of reading indexed properties up to the requested length. Entity and call totals could not expose this. The additional diagnostic records each table's entire byte range at the end of the run.

| Table | Node elements | V28 elements | Node bytes | V28 bytes |
|---|---:|---:|---:|---:|
| linear | 256 | 1 | 1,024 | 4 |
| pigment | 65,536 | 1 | 65,536 | 1 |
| fold | 128 | 1 | 128 | 1 |
| relief2 | 4,096 | 1 | 16,384 | 4 |

Treat all scene timings through V28 as diagnostic. Matching simulation data still makes the village comparisons useful. [V28 profile and failed check](results/v28-profiles.json) preserves this failure. At that point 303 selected Rust tests passed, 160 were filtered out and 41 independently compiled JavaScript cases matched Node. The subsequent [array-like input probe](array-like.js) specifically targets this gap.

### V31 array-like sources and the second look at text reads

The earlier executable failed [array-like.js](array-like.js). Its 257-element construction had length one and its mapper did not see the expected mutation or receiver. V31 passed that case and all 43 other compiled JavaScript probes. The isolated test subset passed 309 cases with 160 filtered out. Nine profiler tests passed. The native vector probe produced `[512,640,768,1,true]` with the registered module, and the two emitted vector IR files compared byte for byte.

For a non-iterable array-like object the runtime reads the length once, reads each current property, calls the mapper with its receiver and index, then converts the result before advancing to the next property. An iterable typed source is consumed before mapping. A normal `Array.from` mapper interleaves with iterator advancement. This distinction matters if getters or the mapper mutate later items. The number of runtime service calls fell to 6,410,317 in the village and 19,587,701 in the scene. Counts include initialization, work outside the windows and final state serialization.

The complete table check first passed on V31. The four original arrays contain 256, 65,536, 128 and 4,096 elements. Their active ranges contain 83,072 bytes combined. The 295,300-byte comparison line including names and lengths has SHA-256 `0892a6aedb66756e1c7acdffbb54d4f2b29db92254fc928fd0835a5cc49db7c6`. The two final state graphs matched at 289,091 visited values for the village and 289,102 for the scene. The latter contains 33 arrays and 51,257 records. Both supplementary records had empty exception lists.

The scene still invoked the native text-unit service 1,599,111 times. The generated one-argument receiver helper (`lumen_local_137363521` in V31) had no test for the full TextUnitAt method word. JavaScript strict functions and ordinary functions use different write rules. The initial text lowering required every rule to be identical. A checked in-bounds read needs agreement on the index policy, text units and result tag. The later version tests those specific requirements. Keep a separate counter for short strings, views, concatenations, non-ASCII buffers and plain ASCII hits before attributing a speedup.

### Six rotating rounds through V28

The [village run](results/through-v28-village.json) and [diagnostic scene run](results/through-v28-scene.json) each compared 56 complete state outputs, including one warmup per executable. All 112 passed this particular comparison. The tables use medians in milliseconds. “Total” is the median of the per-run sums. “Paired” divides each round by the Node time for that same round. The process wall includes startup, work outside the windows and state serialization.

| Runtime | Generation | Construction | Production | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 76.5 | 19.5 | 32 | 128 | 116–139 | 267 | 1.00× | 29.7% | 1.00–1.00× |
| V11 | 599.5 | 153 | 466 | 1,223.5 | 1,194–1,251 | 1,886.5 | 9.56× | 19.4% | 9.00–10.56× |
| V15 | 532 | 140 | 405.5 | 1,080 | 1,042–1,103 | 1,700.5 | 8.44× | 22.1% | 7.75–9.34× |
| V18 | 462.5 | 135 | 395 | 997 | 961–1,028 | 1,556.5 | 7.79× | 19.1% | 7.00–8.86× |
| V20 | 436.5 | 126 | 359.5 | 918 | 904–986 | 1,452.5 | 7.17× | 17.2% | 6.53–8.50× |
| V24 | 463.5 | 137.5 | 395.5 | 998.5 | 971–1,058 | 1,564 | 7.80× | 23.4% | 7.12–9.12× |
| V26 | 409.5 | 121 | 312 | 843 | 821–889 | 1,369.5 | 6.59× | 30.5% | 6.04–7.20× |
| V28 | 412.5 | 115 | 309 | 836 | 818–854 | 1,363 | 6.53× | 23.1% | 6.04–7.29× |

V28 reduced village phase time by 31.7% relative to V11 in this series. The 7 ms difference between V26 and V28 falls inside the observed variation. V24 regressed relative to V20, in line with the lost specializations described earlier. No version beat Node. The largest remaining absolute costs in the simulation were generation and production.

The following **scene comparison has a known correctness failure** in the rendering lookup tables. Use it to locate changes in cost. A replacement has to reproduce the actual table contents before its speed is useful.

| Runtime | Generation | Construction | Production | First draw | 60 frames | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 65 | 18.5 | 28 | 493 | 27.5 | 630.5 | 613–684 | 829 | 1.00× | 23.9% | 1.00–1.00× |
| V11 | 544.5 | 145.5 | 426.5 | 4,468.5 | 325.5 | 5,901.5 | 5,864–6,036 | 6,845.5 | 9.36× | 19.4% | 8.63–9.58× |
| V15 | 498.5 | 134 | 366.5 | 2,962.5 | 234.5 | 4,189 | 4,077–4,496 | 5,024.5 | 6.64× | 20.9% | 6.11–7.15× |
| V18 | 435 | 129.5 | 364.5 | 2,832 | 230 | 3,993 | 3,951–4,383 | 4,742 | 6.33× | 20.0% | 5.92–6.97× |
| V20 | 428 | 133 | 365 | 2,832.5 | 232 | 3,999.5 | 3,930–4,481 | 4,743 | 6.34× | 21.5% | 5.99–6.55× |
| V24 | 439.5 | 135 | 379.5 | 3,963 | 237.5 | 5,149 | 5,120–5,741 | 5,928.5 | 8.17× | 19.1% | 7.78–8.42× |
| V26 | 381 | 112 | 276.5 | 2,529 | 223.5 | 3,522.5 | 3,491–3,632 | 4,230.5 | 5.59× | 18.0% | 5.31–5.69× |
| V28 | 381.5 | 112.5 | 283 | 2,538.5 | 221 | 3,536 | 3,491–3,663 | 4,249.5 | 5.61× | 18.0% | 5.30–5.69× |

### V33 current lengths, list appends and object identity

The [V33 receipt](results/v33-profiles.json) records 312 passing VM tests with 160 filtered, 45 compiled JavaScript comparisons, two unchanged saved states and the supplementary checkpoints. Ten profiler tests passed. The first version of the new length test tried to write a read-only property. The corrected test checks rejection first and then installs an actual accessor. It still checks resize, prototype changes and method cache invalidation. In the village the runtime handled 139,691 length reads, down from 341,927. Total service calls fell to 6,208,074 for the village and 17,181,277 for the scene.

The scene still called TextUnitAt 1,599,111 times. The profiler classified 1,556,864 calls as ASCII text with a numeric index and 42,247 as short inline strings. The next largest native method group was 1,042,306 MapGet calls. The village still made 266,270 closures, performed 742,882 capture operations and allocated 323,905 cells. The self sample profile placed 316 of 545 village samples in the runtime and driver, and 819 of 1,595 in the scene. The remaining time includes generated guest functions, copy and call helpers, and specialized functions.

### Six rotating rounds through V33

Both [village](results/through-v33-village.json) and [scene](results/through-v33-scene.json) runs checked 21 outputs each including warmups. The unit is milliseconds. Each total is the median of the per-run sum. CPU busy is the whole computer over the process window. The paired column compares each runtime with Node in the same round. The village change was small relative to the spread. The scene total fell by 8.0%, with the largest saving in initial scene construction. All saved-state comparisons passed. Treat these scene numbers as diagnostic because of the additional command difference below.

| Runtime | Generation | Construction | Production | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 64 | 16.5 | 27.5 | 107.5 | 105–118 | 229.5 | 1.00× | 14.2% | 1.00–1.00× |
| V31 | 358 | 114 | 284.5 | 760 | 752–790 | 1,228 | 7.07× | 9.2% | 6.38–7.38× |
| V33 | 340 | 111 | 291 | 746 | 734–773 | 1,213 | 6.94× | 11.7% | 6.25–7.36× |

| Runtime | Generation | Construction | Production | First draw | 60 frames | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 65.5 | 18 | 27.5 | 486 | 25 | 621.5 | 599–653 | 819 | 1.00× | 21.0% | 1.00–1.00× |
| V31 | 364 | 113 | 273.5 | 2,434.5 | 213 | 3,400 | 3,290–3,430 | 4,127 | 5.47× | 18.2% | 5.25–5.51× |
| V33 | 348 | 114.5 | 285 | 2,216 | 167 | 3,127 | 3,055–3,204 | 3,800.5 | 5.03× | 17.9% | 4.80–5.10× |

The [command comparison](results/v33-draws.json) found exactly 11 different x coordinates for actor 18973, out of 59,700 commands. The maximum absolute difference was 3.41 × 10⁻¹³. Every one of the 13,986,288 bytes submitted as texture or uniform data matched. The state and count checks alone missed this discrepancy.

For a controlled test, rename only the import `lumen_math_hypot` in a copy of the V33 diagnostic COFF object with `llvm-objcopy --redefine-sym`. Link the same archive with a local two-coordinate norm that divides the absolute coordinates by their largest magnitude, takes the square root of the sum of their squares, and rescales. Handle infinity before NaN, then zero, and disable contraction. The [controlled result](results/v33-scaled-draws.json) matched all 61,823 lines of command metadata and upload data and both saved states. That redirection is diagnostic only. The compiler change uses the shared ECMAScript math helper under a separate language rule. Other language modes retain their existing math policy.

### V34 native argument binding

The [V34 binding receipt](results/v34-profiles.json) records 314 passing tests with 160 filtered and the native registration check. The same V33 guest objects linked to the new binding archive matched both saved states. The one-off village phases were 350, 116 and 287 ms. The scene phases were 344, 117, 296, 2,236 and 165 ms. See [the separate binding profile](bindings.md#native-records-measured-with-two-runtime-archives) for paired timings. These executables still use the earlier math import.

### V37 a complete command match and a measured map hit

[V37](results/v37-profiles.json) passed 319 selected VM tests with 160 filtered, 49 compiled JavaScript comparisons and the separate registered vector check. Three tests in the shared ECMAScript math module and the JavaScript interpreter's math test passed. The [fractional movement probe](scaled-hypot.js) covers very small and large inputs, signed zero, NaN and infinity, repeated steps, a replaced method and its restoration.

This was the first fresh compiler and runtime pair to pass the [drawing comparison](results/v37-draws.json) as well as both states, all supplementary checkpoints, all four lookup tables and the final graph traversal. Node and Lumen emitted the same 59,700 commands and 13,986,288 upload bytes. The recording hash was `424edb8eba24ad864f1fd168d6541f9cff66b1ee1bf6cfacd79c2e90013cb3c2`. The two-argument fast path and ordinary JS implementation now call the same scaled norm in `lumen-common`. The compiled binary form imports `lumen_math_js_hypot` through the existing optional ECMAScript math feature. The algorithm can differ by one rounding step from a norm designed for the nearest representable mathematical result. Other languages retain their existing policy.

The scene service trace counted 797,628 successful calls to the new read-only identity lookup in the specialized path. The general MapGet count fell from 1,042,306 to 244,678. Total creation requests fell from 2,490,038 to 2,009,790 and 1,583,477 numeric coordinate objects remained. In the separate instrumented IR the body of `unprojectGround` ran 83 times, down from 797,711. Its scalar version completed 797,628 calls and bailed 80 times. The 89 specialized scene units completed 64,360,396 calls with 77,927 bailouts. The scene made 16,222,212 runtime calls when the new lookup is included. The village made 6,209,475.

The lookup is valid only for a current plain positive entry with the right identity-key semantics. The code checks the actual native method, the receiver and its lookup chain, and the live typed view before consuming the borrowed word. No borrowed address may survive an effect, release or allocation. Objects importing `lumen_v1_lookup_identity` need a matching managed runtime. Existing object layouts were retained. An older archive lacking the export will fail to link the new object.

Single verification runs took 349, 115 and 292 ms for the village and 337, 112, 278, 1,951 and 163 ms for the scene. The matched command check is a separate, untimed run. Use the rotating series for speed comparisons.

### V38 every recorded update

[The validation record](results/v38-profiles.json) includes the first complete update stream. The village matched all 700 serialized states (1,019,482,493 bytes). The scene matched all 770 states (1,121,533,224 bytes). Each update has a separate byte count and SHA-256 digest. The aggregate hash includes a newline separator after each state. The independent graph, table, draw and original final-state checks also passed. All 59,700 renderer commands and 13,986,288 upload bytes matched. This checks data and commands delivered to the simulated host. It cannot verify the pixels a real GPU would display.

The program exposes the same function through several names and chooses a closure at a control-flow join. V38 uses those observations as predictions. A matching current function and a valid environment are still necessary. In the diagnostic scene build, 743,599 of 743,600 grass calls, 560,681 of 560,682 stream calls and 560,389 of 560,682 distance calls on that field took the numeric path. The earlier build ran each of these in an ordinary body. The speed objects made 5,465,876 village and 15,462,537 scene service calls.

The isolated batch passed 321 Rust tests with 160 filtered out, 50 independent JavaScript comparisons and the native vector test. The untimed replay is compiled from a separate entry that adds the diagnostic writes. Its hash and object hash are recorded separately. One verification run on the original input reported 320, 107 and 262 ms for the village and 323, 107, 247, 1,854 and 162 ms for the scene.

### Six rotating rounds through V41

All 28 [village](results/through-v41-village.json) and 28 [scene](results/through-v41-scene.json) runs agreed with the original saved states, including each warmup. The [V41 tests and diagnostic replay](results/v41-profiles.json) include 328 targeted Rust tests with 160 filtered out, 52 JavaScript comparisons, native vector checks, 1,470 per-update matches and all scene commands and uploads. The replay has a separate binary to keep hashing and logging outside the benchmark. Each reported time is the median in milliseconds. Phase medians need not sum to the median total.

| Runtime | Generation | Construction | Production | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 66 | 17.5 | 28 | 111.5 | 105–117 | 236 | 1.00× | 19.9% | 1.00–1.00× |
| V37 | 347 | 113 | 289 | 755.5 | 741–762 | 1,224.5 | 6.78× | 15.1% | 6.42–7.06× |
| V38 | 342 | 107.5 | 270 | 719.5 | 698–736 | 1,188.5 | 6.45× | 17.6% | 6.09–6.81× |
| V41 | 286 | 109 | 276.5 | 673 | 653–696 | 1,087 | 6.04× | 16.1% | 5.79–6.26× |

| Runtime | Generation | Construction | Production | First draw | 60 frames | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 64 | 17.5 | 27 | 478.5 | 25 | 615 | 603–642 | 812.5 | 1.00× | 16.2% | 1.00–1.00× |
| V37 | 330.5 | 111.5 | 274.5 | 1,950.5 | 161 | 2,836.5 | 2,820–2,865 | 3,501 | 4.61× | 9.3% | 4.43–4.70× |
| V38 | 325.5 | 109 | 258.5 | 1,884 | 161.5 | 2,736 | 2,703–2,807 | 3,398 | 4.45× | 11.5% | 4.21–4.66× |
| V41 | 273 | 109.5 | 249 | 1,865.5 | 163 | 2,661 | 2,640–2,716 | 3,234.5 | 4.33× | 10.3% | 4.14–4.42× |

The paired ranges for village generation shifted after the callback changes. The median for generation fell from 342 ms in V38 to 286 ms in V41. The village made 213,953 fewer native calls but added 253,572 checks of the callback target. The total rose from 5,465,876 to 5,505,495 runtime entries. That count includes short guards and calls that can execute whole callbacks. Timing the same workload matters more than minimizing that count.

First draw, including construction of the scene and CPU-side recording, took a median 1,865.5 ms in V41 and 478.5 ms in Node. The 60 update-and-record cycles took 163 and 25 ms. These runs did not time GPU rendering or presentation. The scene made 15,499,672 service calls. Of 1,533 self samples, 696 mapped to guest symbols and 376 mapped to symbols whose diagnostic builds exceeded the current large-function threshold of 1,500 LLVM blocks.

### V42 and V46 conversion and field checks

The [V42 run](results/v42-profiles.json) passed 329 targeted Rust tests with 160 excluded by the filter, all 53 JavaScript comparisons, the real binding checks, the 700 and 770 update replays, and the complete drawing log. Against V41 the only service-count change in the village was 270,554 fewer calls through the generic call-site helper. That left 5,234,941 total entries. The scene used 15,093,772, a reduction of 405,900. The profiles are diagnostic counts. Only the rotating runs below are used to compare speed.

The four identity-learning attempts at a call site exposed another cost. The village executed 743,600 grid tests, each ending with a numeric conversion. Only 202,908 generic calls disappeared in generation, 7 in construction, and none in production. Another 67,639 disappeared outside those clock windows. The cache charged a new attempt on every invalidation of the prototype epoch, even for the same retained conversion object. The subsequent experiment checks the current hook on each new epoch while charging the identity limit only to different objects.

[V46](results/v46-profiles.json) passed 333 targeted Rust tests, with 160 filtered out. Both ordinary programs and both service-count runs agreed with the saved game states. All 1,470 update snapshots, 59,700 recorded commands and 13,986,288 upload bytes agreed with Node. The native vector probe produced the same IR using the module and its emitted signature. Service totals reached 4,916,168 village and 14,149,246 scene. Village field reads through the runtime fell from 824,420 to 574,039. In a separate build instrumented at specialized function entries and returns, `walkable` had 1,001,063 successful exits and 4 retries, compared with 954,852 and 47,170 in V42. Calls to the general `canWalk` body fell from 29,875 to 1. Numeric coordinate allocations fell from 31,709 to 1,834.

**An independent probe failed.** Of 57 JavaScript comparisons, 56 agreed with Node. The [four-layout test](four-layouts.js) converts an existing accessor to a data property at iteration 80. The JavaScript prelude used an ordinary indexed assignment, which called the setter. Lumen observed 32 reads and a write sum of 1,267. Node observed 16 and 476. Rebuilding that input with the earlier V42 compiler and runtime produced the same incorrect bytes as V46 (SHA-256 `08aa2bbdd249853c6f2b9aba60ccf62dea197c1ad3df96aeabb4dd006242c1d0`). That isolates the symptom from the new cache. The proposed repair uses property definition and preserves the existing enumerability when the descriptor omits it. This distinction also matters for [spread and destructuring](spread.js).

### V48 property definition, spread and indexed reads

[V48](results/v48-profiles.json) passed 336 targeted Rust tests with 160 filtered, all 60 standalone JavaScript comparisons and the 12 profiler tests. The original setter is no longer invoked when the descriptor replaces it with a data property. [Descriptor conversion](descriptors.js) also checks how getters on the descriptor are observed. This does not establish full JavaScript descriptor conformance. Ordinary properties still have limitations around separately retaining and reporting writability and configurability.

The village replay agreed on all 700 updates. The scene agreed on all 770, including the 70 additional update and draw steps. The command stream and upload bytes were identical to the V38 references. The number of runtime entries stayed at 4,916,168 and 14,149,246. The changes to property definition and spread affect work inside those entries.

| Service observations | Village | Scene |
|---|---:|---:|
| Indexed reads | 492,595 | 820,970 |
| Indexed reads with a recognized constant name | 430,412 | 464,519 |
| Named reads with a layout and slots before lookup | 352,617 | 374,368 |
| Named reads producing undefined | 151,375 | 156,756 |
| Named reads producing a number | 198,390 | 214,940 |
| Field reads on a receiver with a layout and slots | 233,107 | 317,283 |

The name hint and layout are observed before the service overwrites its destination. The result tag is observed after success. These populations overlap. A receiver with slots can still lack the requested name and a present property can contain undefined. A negative cache would need an independent proof for prototypes and hooks.

### V50 text reads and prototype misses

[V50](results/v50-profiles.json) passed 338 targeted Rust tests with 160 filtered, 13 profiler tests, the native vector case and 61 of 62 independent JavaScript comparisons. Both update streams matched. The drawing command stream again matched, including every uploaded byte. The [prototype probe](prototype-names.js) found an inherited value beyond an explicit null ancestor. Both V48 and V50 produced the same incorrect bytes, SHA-256 `2f97165206a997ee1bfe0cec7b48910f7835381ff99415ff14acf7be4f2ae558`. This was reproducible before the extension-name cache.

The former character-read path required equality of every rule bit throughout the compilation unit. Unrelated differences in write policy prevented a match. The new guard compares the text mode, indexing convention and number representation used by this operation. It verifies the actual native method, storage, receiver, mode and index before reading. Short inline ASCII text uses the same content check. Unicode, range and method changes are covered by [text-strict.js](text-strict.js).

The scene entered the runtime 12,550,135 times, down from 14,149,246. All 1,599,111 calls to the text-unit service disappeared. The village stayed at 4,916,168 entries. Six sampled executions of each workload also point to the grid loops in construction and production, the visitor and forest-edge calculation in generation, and the terrain layers in the first draw. Attributing runtime samples to a caller uses a return-address heuristic. The service counts use instrumented call sites.

### Six rotating rounds through V50

All 42 outputs per workload matched the original Node reference, including the discarded first round. Timings are phase medians in milliseconds. Each total is the median of the individual run totals. Ranges and CPU load are included so small timing changes can be judged against observed variation. The [village](results/through-v50-village.json) improved by 11.0% and the [scene](results/through-v50-scene.json) by 14.4% from V41 within this comparison. The V48 to V50 scene change combines the text and prototype work. The separate timing does not isolate a speedup for every edit.

| Runtime | Generation | Construction | Production | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 68 | 17 | 28 | 113 | 112–120 | 241 | 1.00× | 26.2% | 1.00–1.00× |
| V41 | 303.5 | 110 | 275.5 | 685 | 674–726 | 1,112.5 | 6.06× | 19.8% | 5.90–6.43× |
| V42 | 268.5 | 109 | 275 | 652.5 | 635–697 | 1,068.5 | 5.77× | 19.4% | 5.63–6.22× |
| V46 | 259 | 111 | 272 | 641 | 633–724 | 1,044.5 | 5.67× | 17.6% | 5.55–6.46× |
| V48 | 263.5 | 106 | 262 | 631 | 626–679 | 1,038 | 5.58× | 20.5% | 5.46–6.06× |
| V50 | 260.5 | 96 | 250 | 609.5 | 587–661 | 1,004.5 | 5.39× | 21.8% | 5.06–5.61× |

| Runtime | Generation | Construction | Production | First draw | 60 frames | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 68 | 19 | 28.5 | 494.5 | 25.5 | 633.5 | 624–680 | 831 | 1.00× | 25.2% | 1.00–1.00× |
| V41 | 285.5 | 109 | 260 | 1,917.5 | 173 | 2,745.5 | 2,696–2,904 | 3,348.5 | 4.33× | 16.8% | 4.08–4.42× |
| V42 | 261.5 | 109 | 263 | 1,901 | 167 | 2,700 | 2,640–2,776 | 3,284 | 4.26× | 19.4% | 4.00–4.32× |
| V46 | 240.5 | 108 | 246.5 | 1,878 | 172.5 | 2,645 | 2,573–2,843 | 3,213.5 | 4.18× | 18.6% | 3.94–4.49× |
| V48 | 242.5 | 104.5 | 248 | 1,639 | 162 | 2,398 | 2,321–2,625 | 2,967 | 3.79× | 17.4% | 3.63–4.15× |
| V50 | 259 | 95 | 236 | 1,611 | 141 | 2,350 | 2,252–2,491 | 2,886 | 3.71× | 19.5% | 3.59–3.85× |

### V52 guarded stores and an indexed load

[V52](results/v52-profiles.json) passed 341 targeted Rust tests with 160 filtered, 13 profiler tests, the native vector comparison and all 65 JavaScript comparisons. [Prototype ancestry](prototype-end.js) now stops at an explicit null, including after method cache warmup. Both update streams, graph diagnostics, every draw command and all upload bytes matched Node on the original map.

| Original input | V50 runtime calls | V52 runtime calls | Change |
|---|---:|---:|---:|
| Village | 4,916,168 | 4,916,158 | −10 |
| Scene | 12,550,135 | 12,554,874 | +4,739 |

The extra pure paths succeeded on 12,249 additional calls to `density`. The reachability visitor was still entered 675,657 times in its ordinary form. Before a guard can help it, the call needs to be recognized. Its closure is copied to a local before a constructor that clears the earlier prediction. The additional variant also attempted the numeric body of `paint` 238 times without completing it. Both effects matter when judging a change by actual cycles.

### V52 on the larger game snapshot

[The 325 × 325 reference](results/v52-map325-replays.json) uses the newer village and scene bundles. V52 and Node produced the same ordinary serialized states and scene counters, including 28,674 entities and 59,969 calls. The extra checkpoint comparisons also matched, including all four lookup tables. Timings on this map belong to a separate comparison.

| Stream | Updates | Serialized bytes including line breaks | Aggregate SHA-256 |
|---|---:|---:|---|
| Village | 700 | 1,582,144,820 | ae8e6b96f4b1785f0dc3af8ecae30c0f9a3dcab11030e6dddfa843b2b876bb05 |
| Scene | 770 | 1,740,434,667 | dc278674038d48c34e1079e321589ed6754b0e62c72f8dbf3ea54d1b23b2ee80 |

All 88,644 drawing commands and 16,126,608 uploaded bytes agreed. The command log digest was 71b9fae007e9f16780f328af4749f2ee7167bc5a49da4c9c06e5718f613f2969. The instrumented stream includes scene operations such as spawning and destroying entities in addition to the narrower engine call counter.

### V57 temporary records, captured values and callback identity

[V57](results/v57-profiles.json) passed 348 targeted Rust tests with 160 filtered, 14 profiling tests, and the native vector signature and output comparisons. The two ordinary bundles and both complete replays matched Node. The separate [fresh callback case](fresh-callbacks.js) was the single difference in 70 JavaScript probes. A numeric accessor at position 1 returned the original value 2 and omitted three getter effects. This failure is outside the game state comparison.

| Dynamic observation | V52 village | V57 village | V52 scene | V57 scene |
|---|---:|---:|---:|---:|
| Runtime calls | 4,916,158 | 2,652,354 | 12,554,874 | 7,452,823 |
| Capture | 742,882 | 162,099 | 964,863 | 173,814 |
| Create cell | 323,905 | 22,739 | 401,954 | 100,228 |
| Create closure | 266,270 | 46,541 | 339,562 | 49,737 |
| Arithmetic | 219,042 | 1,466 | 424,255 | 62,162 |
| New numeric x/y objects | 1,834 | 1,834 | 1,553,603 | 439,421 |

The scene avoided 1,114,182 object creations. The number of numeric coordinate records decreased by exactly the same amount. Arithmetic or a closure read between a fresh object and its consumer had prevented scalar code in terrain lighting and fog. Among the remaining allocation sites, turf accounted for 312,523 calls to the creation service. A method read sits between the returned point and the two reads of its coordinates.

A separate probe at the direct call helpers counted 18,097,502 entries in the scene. The most frequent targets included 4,673,789 Min, 3,302,701 Max, 1,793,256 Round and 1,599,111 TextUnitAt calls. Of those, paint alone requested 2,296,539 Min calls. The counters include setup and warmups. The TextUnitAt helpers already completed those calls in generated code. The amount of time spent moving arguments and checking targets remains worth measuring even after a runtime service disappears.

### Six rotating rounds through V57

The [village](results/through-v57-village.json) and [scene](results/through-v57-scene.json) runs each checked 28 outputs, including one discarded warmup per program. All matched. Durations are in milliseconds. Phase medians need not sum to the median total. Relative to V52 in these rounds, V57 reduced the village median by 8.5% and the scene median by 5.2%. Production in the scene was essentially flat. The much larger falls in service counts show why call totals alone cannot predict runtime.

| Runtime | Generation | Construction | Production | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 69.5 | 17.5 | 28.5 | 114 | 113–121 | 246 | 1.00× | 27.1% | 1.00–1.00× |
| V50 | 265.5 | 94 | 246.5 | 620 | 601–626 | 1,029.5 | 5.44× | 21.8% | 4.97–5.52× |
| V52 | 259 | 97.5 | 255 | 614.5 | 596–648 | 1,009 | 5.39× | 23.1% | 5.22–5.55× |
| V57 | 229 | 88 | 245.5 | 562.5 | 548–584 | 925 | 4.93× | 25.0% | 4.53–5.12× |

| Runtime | Generation | Construction | Production | First draw | 60 frames | Total | Observed totals | Process wall | Total ÷ Node | CPU busy | Paired ÷ Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Node | 70.5 | 19.5 | 28.5 | 517.5 | 26.5 | 664 | 627–719 | 878 | 1.00× | 33.1% | 1.00–1.00× |
| V50 | 258.5 | 95.5 | 232 | 1,634 | 149.5 | 2,367.5 | 2,266–2,608 | 2,915 | 3.57× | 24.8% | 3.40–3.74× |
| V52 | 258 | 94.5 | 240.5 | 1,623.5 | 149.5 | 2,356.5 | 2,303–2,556 | 2,912.5 | 3.55× | 23.8% | 3.36–3.73× |
| V57 | 231.5 | 89.5 | 240 | 1,517.5 | 142 | 2,235 | 2,118–2,385 | 2,738.5 | 3.37× | 27.5% | 3.19–3.58× |

### V60 indexed properties, method fields and loop exits

[V60](results/v60-profiles.json) passed 353 targeted VM tests with 160 filtered, a separate portable-text test and all 74 JavaScript comparisons. Both signatures of the vector probe and its output matched. Both ordinary programs, 700 village updates, 770 scene updates, all 59,700 commands and 13,986,288 upload bytes matched Node. The fresh callback failure reproduced with V52. The indexed descriptor case also failed on V57. Numeric list accessors now use their named descriptor and a hole in the dense storage so direct access must check the descriptor. Shrinking the array removes those descriptors.

Reading a method from a plain record can now use a matching field slot. It reads the actual function each time, so replacing a function without changing the layout is safe. Scene calls to the method lookup service went from 733,963 to 94,675. That accounts for the entire reduction from 7,452,823 to 6,813,535 runtime calls. The village count stayed at 2,652,354. This instrumentation counts calls independently of their cost.

The diagnostic IR recorded 1,332,814 exits from the typed village body and 1,943,817 from the scene. The leading village exit is the indexed tile read in `grid`, instruction 79 in this input. It accounted for 135,200 exits outside the timing windows, 202,800 during generation, 67,600 during construction and 338,000 during production. The result is tested for null or undefined and then used as a field receiver. A numeric guess requires leaving the loop for every one of those 743,600 reads. The same issue affects `populate` at 18 and 368, `ridge` at 94 and `relief` at 11. The diagnostic uses an additional compiler logging patch and unoptimized IR, so these frequencies should guide a change whose cost is measured separately.

### V63 short literals and repeated field reads

[V63](results/v63-profiles.json) passed 356 targeted VM tests with 160 filtered, a separate portable-text test, 15 profiling tests, 77 JavaScript comparisons and the native vector checks. Both console programs, both full replays, all uploads, all drawing commands and every extra checkpoint matched Node. The first compilation stopped at a new test that referenced a private lookup constant. Calling the public lookup method exercises the same operation.

| Counter | V60 village | V63 village | V60 scene | V63 scene |
| --- | ---: | ---: | ---: | ---: |
| Get field | 434,464 | 423,799 | 583,436 | 568,734 |
| Total service calls | 2,652,354 | 2,641,692 | 6,813,535 | 6,798,837 |
| Typed exits | 1,332,814 | 1,332,814 | 1,943,817 | 1,943,817 |

An own-property miss now considers the active extension table and hooks before it can return an absent value. Repeated reads of one field may use the same layout cache while the receiver register is unchanged. The cache always checks the current shape. Short ASCII literals can carry their exact existing name hint in the generated code. These three changes do not address the indexed tile exits. The difference in the two service totals includes three additional clear calls in village and four in scene.

### When record fields may stay in registers

The same-looking object can enter Lumen through several interfaces. A binding signature describes a registered callable. A JavaScript object literal supplies its own keys and values. A typed array supplies a view over backing bytes. Each needs its own proof.

| Source | Evidence used for a faster path | What still requires the ordinary operation |
| --- | --- | --- |
| A registered function returning a record | Actual function identity, host signature, ordered and distinct field names, verified allocation | Replacement, a failed host check, conversion, or a non-plain result |
| A readable numeric property | The receiver has the cached shape and readable slots, with a matching field and a numeric value now | Accessors, delegation, missing keys, changed layouts or a different number representation |
| An already allocated nested record or list | The owner remains live, each access checks the current shape or index, and the callee can run without effects | A getter or coercion, a hole, a change to the object, an escaping reference or a failed call check |
| A fresh object returned for immediate field reads | One ordered layout, numeric fields on every return path, no aliases observable after the final read | Any escaping alias, computed property, method lookup or incompatible return path |
| A fresh object passed into a function | Literal names agree on every incoming path. The call checks the actual callee and numeric argument values. Intervening copies can be resolved before writing the frame. Every eliminated temporary is dead on all exits | Unknown keys, a live temporary, a visible write, a changed callable or a callee that could expose the object |
| A typed view | Element type, live owner, offset, current backing length, bounds and operation-specific rules | Detached storage, growth or shrinkage invalidating the bounds, converting an object, or an unsupported element type |

For the last two object optimizations the private call returns a status. It commits the result only after the full pure operation succeeds. If the check fails, the original code executes from the first skipped instruction. The optimizer must never retry after having called a getter, performed a write or released an input.

This table describes eligibility. Use the call counts and final-state comparisons for evidence that a workload exercised a particular path.

### Additional compiler and runtime batches

The following lists what was submitted for testing. A planned transformation alone does not establish that the emitted object executed that path. Consult the measured results separately.

| Batch | Changes to inspect | Independent regression cases |
|---|---|---|
| V12–15 | Descriptor presence on indexed views, borrowed input lifetime, scalar record returns, primitive text methods, selection of captured callees, loop-local cursors and grouped checked writes | [Membership](presence.js), [field projection](projection.js), [numeric records](returnrecord.js), [text units](textunits.js), [collection methods](methodmaps.js), [indexed loops](gather.js) |
| V16–18 | Retained callable identity for alternate arities, scalar callbacks, frame cleanup, guarded reads through an object or list, immutable captures, bypassing a temporary literal only when all aliases die | [Arity and callbacks](calls.js), [keys](callbackkeys.js), [lifetimes](life.js), [nested reads](borrowed.js), [argument records](pack.js), [captures](captured.js) |
| V19–20 | Second field layout with a range-checked slot, numeric properties of a captured object, straight-line scalar code without redundant block arguments and guards against own index hooks | The earlier nested reads, numeric and layout checks, plus VM tests with hooks and a second shape |
| V21–22 | Forward bounded chains of captured values through pure calls. Resolve arguments against slots that exist before consecutive copies. Leave the activation unchanged until every check succeeds | [Closure replacement](nested.js), [argument order and operation effects](copyargs.js) |
| V23–24 | Read live callback items under an explicit language rule. Check a borrowed word’s actual double tag when arithmetic first needs it. Keep pointers private to a pure call | [List mutation](live-items.js), [nested numeric properties](nested-fields.js) |
| V25–26 | Scale the number of candidate requests with module size under absolute and per-function limits, preserve view identity and live elements during callbacks, project arguments and results inside typed loops | [Aliased and resized callback views](callback-views.js), [record loops](record-loops.js), [object keys](object-keys.js), [escaping results](escaping-records.js) |
| V27–28 | Resolve binding field names in the active runtime, avoid a second lookup when constructing a record, distinguish direct captures from cells, handle bounded resizable buffers | [Bound vector costs](vecmath-cost.mjs), [immutable and mutable captures](direct-captures.js), [view resizing](resizable.js) |
| V29–31 | Read array-like sources by index, check the actual text-unit method, prepare exact whole-number remainder and guarded binary math calls | [Array-like sources](array-like.js), [text units](textunits.js), [remainders](remainders.js), [binary math](binary-math.js) |
| V32–34 | Recheck view length and prototype guards, handle an ordinary list push or positive object-key hit directly, avoid small temporary argument vectors in bindings | [View lengths](typed-length.js), [object keys](object-keys.js), [binding probe](bindingaudit.js) |
| V35–37 | Track exclusive ownership of fresh records, combine caller/callee projections, borrow a typed view through an identity hit on a checked map | [Exclusive updates](mutable-records.js), [composition](compose-records.js), [view lookup](identity-views.js) |
| V38 | Nominate methods exported under a different name, closures assigned through control-flow joins and forwarded callback arguments. Check actual identities on every use | [Changing targets](function-hints.js) |
| V39–41 | Extend numeric scans to dense lists, merge an optional read with an actual nil word, share checked transitive dependencies with ordinary scalar calls | [Lists and views](dense-scans.js), [callback replacement and failure](callback-guards.js) |
| V42 | Require a validated watched call hook before lowering a boxed numeric constructor on scalar values | [Mutable conversion hooks](number-hooks.js) |
| V43–46 | Reuse proven machine inputs across a projected call, use name hints for positive own properties, cache four observed layouts in the existing field site, handle strict empty-tag comparisons before calling the runtime | [Machine inputs](machine-inputs.js), [named indices](named-indices.js), [four layouts](four-layouts.js), [empty tags](empty-tags.js) |
| V47–48 | Copy ordinary data slots into distinct storage, preserve own-property definition and rest exclusions, reuse a checked shape transition for an enumerable addition | [Spread and assignment](spread.js), [data and accessors](definitions.js), [descriptor conversion](descriptors.js) |
| V49–50 | Reuse internal names when looking up prototype extensions, allow one text-unit stub across compatible rule sets and read immediate strings with checked length, mode and byte offsets | [Prototype changes](prototype-names.js), [strict and non-strict text](text-strict.js) |
| V51–52 | Accept a numeric element from either a verified packed view or a dense list. Restart an effect-free prefix if the chosen branch needs a store | [Number sources](indexed-numbers.js), [writes and exceptions](conditional-stores.js) |
| V53–54 | Pass captures from a fresh callback directly into a checked finite scan. Replace eligible local cells after proving initialization, absence of aliases and lack of later writes | [Method replacement and escape](fresh-callbacks.js), [changing captured locals](local-cells.js) |
| V55–56 | Keep numeric result columns through pure arithmetic and reads of captured numbers. Recognize a checked captured callee and literal receiver between a temporary object and a call | [Arithmetic and coercion](interleaved-fields.js), [callee changes and escape](deferred-callee.js) |
| V57 | Use the property cache in straight-line helpers and release a previous owner only after the count or arithmetic payload is available | [Reused destinations](destination-owners.js) |
| V58 | Fill a checked span directly, share byte-pattern handling and preserve equal-kind copies, including overlapping views. A named descriptor at a list position makes dense reads and writes miss | [Bulk operations and conversion effects](bulk-bytes.js), [indexed descriptors](indexed-descriptors.js) |
| V59 | Cache the location of an own field that is called, then read the current callable from that instance. Check the function identity at the call itself | [Multiple receivers, replacement and inheritance](called-slots.js) |
| V60 | Read a captured callee and a literal nil receiver without materializing the argument copies. Keep every unrelated read or needed receiver | [Captured call and exception](captured-call.js) |
| V61 | After an own miss, recheck the active prototype table, builtins and hooks before returning an absent result | [Absent and inherited properties](absent-fields.js) |
| V62–63 | Share guarded layout history for a repeated plain read. Emit short ASCII constants with the same mode, bits and name hint as the loaded image | [Repeated reads](repeat-fields.js), [inline text boundaries](short-literals.js) |
| V64 | Close a private item cursor directly only after exhausting its entire verified span. Leave a failed step at its original position | [Empty, partial, numeric and accessor iteration](cursor-exits.js) |
| V65 | Read a second plain field directly when the intermediate value is private and both layout checks succeed | [Chained reads and accessors](nested-reads.js) |
| V66–67 | Keep one numeric capture or global in a register during a leaf call, commit once after guards, and reject nested writes or ambiguous aliases | [Conditional writes and changing callees](staged-cell.js) |
| V68 | Revalidate a conversion hook on a watched write separately from learning a different callable | [Conversion epochs](conversion-epochs.js) |
| V69–70 | Check the complete dynamic key and either of two positive own layouts before loading an indexed field | [Key order, symbols and accessors](index-layouts.js) |
| V71–72 | Nominate a locally created closure across lost flow facts, verify its identity at the call and test a borrowed element directly when the branch is its final consumer | [Local predictions](local-hints.js), [truth tests and preserved values](truth-indices.js) |
| V73–74 | Restore a prefix shape on a last-field deletion. Trace strong dense values without dispatching through weak-edge cases. Keep resumable positions for all entries, including non-references | [Deletion and order](shape-deletion.js), VM table trace comparisons over mixed layouts and slice widths |
| V75 | Check the selected nonempty word at a numeric default expression and keep the original nil or null test | [Defaults, type changes and getters](numeric-defaults.js) |
| V76–78 | Borrow a verified current named value inside a pure call and support word keys in guarded list callbacks. Preserve getter behavior, the first matching value and undefined on exhaustion | [Callbacks over named and numeric keys](key-scans.js), host lookup and generated scan tests |
| V79–80 | Log original packed array bytes for speculative leaf writes in a bounded private frame. Undo in reverse on a guard miss, including overlapping views | [Writes and aliases](packed-writers.js), exact byte patterns and the frame limit |
| V81–82 | Forward the scalar result to its first destination when the old register dies. Guard an independent method between receiving a private record and extracting its columns | [Callee changes and owners](scalar-destinations.js), [getter and receiver order](called-between.js) |
| V83 | Bypass repeated tests of the same proven boolean on a taken edge | [Short-circuit reads with getters](boolean-chains.js) |
| V84–85 | Append one owned word directly on the registered native push method, with explicit capacity, shape, mutability, length and observation guards | [Growth, holes, references and overrides](list-append.js), layout and register tests |
| V86 | Recognize a consumed indexed value converted to boolean, including negation, in a numeric callback | [Short-circuit word and typed arrays](indexed-negation.js) |
| V87 | Keep the checked in-range conversion in the caller and share the full out-of-range word conversion across cold branches | [Word boundaries and large exponents](word-conversions.js) |
| V88–89 | Forward numeric arguments past copies into a declared library function only after comparing the actual callable tag and full payload at the call. Keep the original argument evaluation order | [Callable replacement, argument effects and numeric boundaries](library-copy.js) |
| V90 | Check an unbound closure's current target and capture count through the read-only view. A bound function or a closure with defaults loses that marker | [Binding and closure replacement](closure-identity.js) |
| V91 | Project a conversion only when the current receiver, hook, version and native function match the declared conversion | [Replacing a number constructor](projected-number.js) |
| V92 | Forward pure numeric expressions from a guarded namespace read to a native call. Keep calls and observable argument evaluation in order | [Namespace and argument effects](namespace-arithmetic.js) |
| V93 | Forward immutable lexical values through intermediate closures. Require a single initialization and reject exposed cells | [Nested captured variables](forwarded-captures.js) |
| V94 | Leave indexed values tagged when the next use tests presence, truth or object fields, or when iteration supplies the key. Track independent numeric loop variables separately | [Mixed lists and iterated names](tagged-loops.js) |
| V95 | Replace a present list word only with a mutable storage guard and a safe prior release. Reject watched tables, accessors and holes | [Shared elements and setters](list-stores.js) |
| V96 | Forward a present array element into a field guard. Skip the empty arm of optional access only when a reference guard has succeeded | [Nulls and indexed accessors](optional-index.js) |
| V97 | Reuse a checked slot across pure comparisons of the same field only when that guard dominates the later uses | [Changing receivers and getter values](comparison-fields.js) |
| V98–99 | Reuse the checked text unit read at a direct method call after checking the exact callable and receiver. Keep the original argument evaluation and the fallback for indirect storage | [Methods, getters, coercion and text width](projected-units.js) |
| V100 | Let the existing native record reader gather positive own data fields from a dictionary. Recheck keys on each call and fall back for an inherited property, getter or conversion | [Deleting a middle field and replacing a getter](vecmath-fields.mjs) |

V25 and V26 include separate checks for copying into a slot that has no existing owner, [object-identity keys in maps](object-keys.js) and [new objects that escape a numeric function](escaping-records.js). An escaping result needs a distinct allocation. The caller can construct it from the scalar result only when its rules agree with the producer and every name fits in an immediate word. The regular allocation service still owns shape selection, register replacement and failure handling.

A projected nested call checks the outer function first. Each child then checks the exact closure retained at a call site of its own parent. Replacing a grandchild therefore invalidates its guard even when the outer function and all of its numeric inputs are unchanged. The limit of 12 counts the combined closure guards and values for one projected environment. When alternative uses of one capture require incompatible layouts or a cycle would exceed this budget, specialization is declined.

For the copy optimization the compiler walks backwards over a short sequence of copies with compatible language rules. It records the original source of each slot in execution order. On success it commits the result and releases overwritten owners. A failed guard resumes at the first copy or at the original object construction. Named locals, live aliases and loop-entry cleanup can shorten the region or rule it out.

The callback change is selected by `Rules::LIVE_CALLBACK_ITEMS` in the JavaScript frontend. The initial length limits the iteration. A callback can change the next value, shorten the array, delete an item or mutate an overlapping view. No managed table or raw buffer borrow crosses the callback. Languages without this rule continue to snapshot the inputs. Typed views still require `aot-buffer`.

### Keeping the game versions separate

The original pinned input exercises a 260 × 260 map. While the compiler work was in progress the game checkout changed, including a 325 × 325 map and faction work. The original measurements continue to use the exact same bytes. An additional snapshot under `target/lst-llvm/snapshot-0145` records the newer bundles and a manifest of their hashes. The game repository was left untouched by the compiler work. Comparisons across snapshots do not establish a compiler speedup.

## Reproduce the inspection

Run from the Lumen root on Windows x64 with the game's assets baked. The toolchain here uses Rust 1.98.0, LLVM 22.1.0 and Node 24.12.0. Use the actual project entry even when the headless harness is unavailable. The harness is local to this checkout and is needed only for the two simulation variants.

```powershell
$env:LUMEN_LLVM_LIB = 'C:\Program Files\LLVM\bin\LLVM-C.dll'
$env:CARGO_BUILD_JOBS = '2'
$env:LUMEN_OPT_STATS = '1'
rtk cargo build --locked --profile fast -p lumen-cli --no-default-features --features js,llvm -j 2
$cli = 'target/fast/lumen-cli.exe'
$out = 'target/lst-llvm/replay'
New-Item -ItemType Directory -Force -Path $out | Out-Null
$game = 'D:/Sources/letssettlethis'
$inputs = [ordered]@{
    studio = "$game/.ember/village.js"
    village = "$game/.ember/perf/village.js"
    scene = "$game/.ember/perf/scene.js"
}
foreach ($key in $inputs.Keys) {
    foreach ($level in 'none','speed') {
        rtk proxy $cli compile $inputs[$key] --backend llvm --emit llvm-ir --llvm-opt $level -o "$out/$key.$level.ll"
        if ($LASTEXITCODE) { throw "$key $level" }
    }
    rtk proxy $cli compile $inputs[$key] --backend llvm --emit obj --llvm-opt speed -o "$out/$key.obj"
    if ($LASTEXITCODE) { throw "$key obj" }
    rtk proxy python docs/letssettlethis-llvm/inspect_ir.py --records "$out/$key.none.ll"
    rtk proxy python docs/letssettlethis-llvm/inspect_ir.py "$out/$key.speed.ll"
}
```

The CLI emits portable IR without a target and selects host settings for an object. A textual IR byte count includes names, annotations and serialized data. The [inspector](inspect_ir.py) counts definitions, conditional branches, floating-point comparisons and direct `call` instructions naming `lumen_d1_*` inside definitions. It excludes declarations, indirect dispatch and the service traffic hidden inside a runtime implementation. One call site in a loop can execute millions of times. The opt-in record report decodes this version of LMD1 and maps registration indices to functions. Its last-seen key loads are a screening heuristic. They are not a reaching-definitions proof. Use the unoptimized dump for this mode, since optimization can rewrite operands and registrations.

For standalone linking use the existing hosted driver and archive builders in [programs.py](../../examples/console-gc/programs.py). Its `runtime_archive` builds the shared managed runtime with trace and codecs. Its `driver_object` compiles the hosted C driver. Link the driver, program object and archive with `clang -fuse-ld=lld` and `-Wl,/STACK:16777216`. These programs enter through `lumen_program_open` and `lumen_program_main`. No source script is passed to the executable.

### Archived IR

Earlier textual IR files under `target/lst-llvm` may have the suffix `.ll.gz`. The uncompressed byte count and SHA-256 are verified before retiring a local uncompressed copy. The inspector, function-entry profiler and saved-run verifier read these files directly, including when given the original `.ll` path. Use the plain text form when passing an archive to LLVM command-line tools. The private storage log is `target/lst-llvm/ir-storage.jsonl`. No source or shipped asset was compressed.

### Compare stdout and count calls

The following Python snippet runs from the Lumen root after the compilation loop. It uses binary file handles so the shell cannot recode large JSON strings. Run the scripts with Python's `-B` option to avoid leaving bytecode in the documentation and examples directories. The driver's stack reservation matches the game run.

```python
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys

sys.path.insert(0, "examples/console-gc")
import programs

os.environ["CARGO_BUILD_JOBS"] = "2"
out = Path("target/lst-llvm/replay").resolve()
game = Path("D:/Sources/letssettlethis")
review = Path("docs/letssettlethis-llvm")
clang = shutil.which("clang")
runtime = programs.runtime_archive(out, rebuild=True)
for case in ("village", "scene"):
    flags = ["-DLUMEN_PROGRAM_LIVE=1048576u", "-DLUMEN_PROGRAM_CHUNKS=1024u"] if case == "scene" else []
    driver = programs.driver_object(out, clang, defines=flags)
    obj = out / (case + ".obj")
    exe = out / (case + ".exe")
    sp.run([clang, "-fuse-ld=lld", driver, obj, runtime,
            "-Wl,/STACK:16777216", "-o", exe], check=True)
    node = out / (case + ".node.out")
    native = out / (case + ".out")
    with node.open("wb") as stream:
        sp.run(["node", game / ".ember/perf" / (case + ".js")], stdout=stream, check=True)
    with native.open("wb") as stream:
        sp.run([exe], stdout=stream, check=True)
    sp.run(["node", review / "check-state.mjs", node, native], check=True)
    sp.run([sys.executable, "-B", review / "profile_services.py", obj, runtime, node,
            out / (case + "-counters"), "--driver", driver], check=True)
```

The [counter tool](profile_services.py) is for single-threaded Windows x64 hosted experiments. It renames the program object's undefined service symbols in a separate copy with `llvm-objcopy`, links wrappers with the same argument order, runs that copy and checks its complete output against Node again. Only calls crossing from compiled code to the runtime are visible. A hit on an inlined field cache does not call the runtime. Neither do ordinary CPU loads and stores. Calls originating inside the archive itself are outside this count. The clear histogram counts individual register words before clearing. A two-field numeric object is any two-field object with two numeric **values**. Its names and identity are unspecified. Never use instrumented timings for a speed claim.

For code size, `llvm-size -A FILE.obj` gives the native section lengths. To distinguish ordinary and batched constant loads in unoptimized IR, inspect `literal_runs` and `literal_slots`. A run is a call to the compiler's local constant loader. Slots count its logical assignments. One service call in that helper's loop represents many executed loads. Candidate key pairs in the record heuristic exclude names invalidated by a run.

### Timings and sampled CPU time

Run [measure.mjs](measure.mjs) against the original bundles and non-instrumented executables. Each command runs once before measurement. Then the starting command rotates by one place every round. Every invocation starts a fresh process, including Node. Even the discarded warm-up must pass both state comparisons. Each measured phase is the elapsed time reported by the original program. `phaseMs` is their sum per run, so its median need not equal the sum of the phase medians. `wallMs` includes process startup, work outside those phases, the other village’s creation, warm-ups, JSON serialization, output capture and exit. `cpuBusyPct` is system-wide utilization during each process. Keep the samples and check for background load.

```powershell
$review = 'docs/letssettlethis-llvm'
$root = 'target/lst-llvm'
$game = 'D:/Sources/letssettlethis/.ember/perf'
rtk proxy node "$review/measure.mjs" "$game/village.js" "$root/compare-village.json" 7 "original=$root/basekeys-on-basekeys/village.exe" "candidate=$root/replay/village.exe"
rtk proxy node "$review/measure.mjs" "$game/scene.js" "$root/compare-scene.json" 5 "original=$root/basekeys-on-basekeys/scene.exe" "candidate=$root/replay/scene.exe"
rtk proxy rustc --edition=2021 -O -C codegen-units=2 tools/wprof.rs -o "$root/wprof.exe"
```

For a separate CPU profile, use the same `obj`, `driver`, `runtime`, `node` reference and `out` from the Python loop above. The hosted driver helper in the current checkout accepts `defines`. If replaying in a checkout with an older helper, compile `examples/console-gc/programs/driver.c` with `clang -O2 -DLUMEN_HOSTED -c`, the same two scene defines as applicable, and `-I examples/console-gc/programs`.

```python
    sp.run([sys.executable, "-B", review / "sample_cpu.py", obj, runtime,
            driver, node, out.parent / "wprof.exe", out / (case + "-samples"), "--phases"], check=True)
    sp.run([sys.executable, "-B", review / "profile_node.py",
            game / ".ember/perf" / (case + ".js"), node, out / ("node-" + case)], check=True)
```

[sample_cpu.py](sample_cpu.py) links with an additional map and uses [wprof](../../tools/wprof.rs) to collect Windows x64 instruction addresses. It checks both program entry points against the mapped COFF text and resolves private Lumen functions from LMD1. The native map can fold symbols and a sample in a system DLL has no guest symbol. [profile_node.py](profile_node.py) groups V8 samples by original bundle line and also reports an inclusive stack count. Sampling intervals, stacks and symbol coverage differ. Use self-sample fractions within each engine to rank costs. The optional `--phases` argument wraps the hosted clock and compares raw Windows performance counter timestamps from the same clock source with each sample. The interval boundaries come from the program's six or ten wall-clock calls. The closing clock service counts toward the interval. Work outside those windows remains visible in a separate group. Neither profile is used for the elapsed-time comparisons.

The `--repeat 6` option launches six independent copies of the mapped executable and checks the output of each before aggregation. Each run has its own wall-clock boundaries. The `guest_attribution` section assigns at most one guest function to each sample. It separates directly sampled functions, inferred callers and unassigned samples. These diagnostics are independent of the interleaved timing sessions.

The optional `--callers` mode also samples stack words on Windows x64. It searches for plausible return addresses immediately after direct calls into mapped code and attributes helper or runtime samples to an estimated guest caller. Inspect the `estimated_guest_callers` field per phase. Inlining, tail calls and indirect entry points can hide frames. An old stack value can look like a return address. Treat these attributions as leads for checking the emitted body and instrumented counters. Only explicit instrumentation provides invocation counts.

Regenerate a Markdown table from any completed series with `rtk proxy node docs/letssettlethis-llvm/measure.mjs --report RESULTS.json`. The table checks the phase sums, medians and number of successful comparisons stored in the input. The paired range divides each run's timed total by Node’s timed total in that same round. The main ratio divides the two medians.

With the optional observation runtime and `profile_services.py --metrics`, the `heap` section of `phases.json` reports allocation and poll deltas between clock reads and the number of live objects at each boundary. Peak slab usage is the cumulative high-water mark by the end of the phase. It excludes external buffer and string allocations. The unmeasured intervals share the `outside` bucket. This observation run has instrumentation overhead.

### Small independent inputs

* [probe.js](probe.js) exercises conversion, aliases, a repeated key, strict and sloppy writes, spreads, strings and effectful field reads.
* `node docs/letssettlethis-llvm/make-probe.mjs target/lst-llvm/replay/stress.js` generates a 2,304-element literal with intervening calls, branches, holes, nested mutable values, negative zero and repeated field names. It also checks promotion of overwritten indices, mixed bounds, numeric map and set keys, prototype reads, getters, and normal and exceptional generator resumption. Compare all output lines with Node. The resulting program is intentionally separate from the game's sources.
* [vecmath.mjs](vecmath.mjs) imports the actual [console example](../../examples/console-gc/src/vecmath.rs) registered through `lumen-bind`. Compile it with `--llvm-native vecmath` and with `--llvm-native vecmath=FILE` for the signature emitted by the example's `native_module_signatures` test via `LUMEN_NATIVE_SIGNATURES`. Build the target archive with the example's `native-vecmath` feature and the driver with `-DLUMEN_NATIVE_MODULES`. The assertions cover all eight exports, replacement of the callable by a JavaScript function, field ordering and caller-visible identity. The expected line is `[512,640,768,1,true]`. The example is independent of Ember.
* [numeric.js](numeric.js) exercises signed products, nonfinite operands, negative zero, method replacement and distinct array and Map keys.
* [bitmix.js](bitmix.js) covers mixed widths and typed-array loads and stores, plus list mutation while iterating.
* [guards.js](guards.js) reuses the same call sites across replacements, deletes, bound calls, exceptions and receiver changes during argument evaluation.
* [records.js](records.js) reads different record layouts through a mutable closure and checks observable getters, inherited fields, holes and aliases.
* [bindingaudit.js](bindingaudit.js) replaces and deletes globals and methods at an existing call site.
* [number-results.js](number-results.js) exercises floating-point semantics at integer-producing JavaScript operations.
* [loopaudit.js](loopaudit.js) combines ordinary and typed indexing, live iterators and changes through aliases.
* [viewkeys.js](viewkeys.js) and [viewfields.js](viewfields.js) exercise typed array keys, bounds, coercion, accessors, symbols and enumeration.
* [forward.js](forward.js) passes views through a second function and changes the captured values and child function.
* [extrema.js](extrema.js) uses one to eight arguments, method replacement, nonnumeric coercion and both signs of zero.
* [cursors.js](cursors.js) covers live lengths, holes, early exits, loops inside loops and a custom iterator.
* [keynumbers.js](keynumbers.js) checks a Map and a Set through enumeration and callbacks, plus arithmetic on numeric text.

* [projection.js](projection.js) and [returnrecord.js](returnrecord.js) check destructuring and returned object fields across calls, including getters, missing properties, multiple return paths and escaping aliases.
* [textunits.js](textunits.js) exercises character unit access, index conversion, out-of-range values and method replacement.
* [methodmaps.js](methodmaps.js) shadows and replaces methods on a receiver and its prototypes, including a change during argument evaluation.
* [gather.js](gather.js) checks cursor position at a failed numeric guard. Repeated keys and non-idempotent updates make double execution visible.
* [calls.js](calls.js) and [callbackkeys.js](callbackkeys.js) exercise predicate callbacks, changed closures with the same code, checked receivers and the side effects of surplus arguments.
* [life.js](life.js) alternates allocated and immediate values and observes their lifetime across calls and failures.
* [borrowed.js](borrowed.js) changes the type, layout and contents of a nested collection between calls. It checks accessors, inheritance, short-circuit evaluation and exceptions.
* [pack.js](pack.js) submits fresh numeric records in different orders, replaces the callee, exposes an alias and forces a conversion to run user code.

* [captured.js](captured.js) changes a captured record's layout, callable and numeric fields between visits. Two readers share a mutable object, and an independent closure updates a captured number.

### Counting numeric completions

Set `LUMEN_VM_JIT_LOG=1` for the `--llvm-opt none` compilation and retain its log beside the IR. The optional [numeric diagnostic](profile_twins.py) takes that IR and matching compiler log, the archive, the driver object, the Node reference output and an empty output folder. For example, inside the earlier Python loop use the following command.

```python
    sp.run([sys.executable, "-B", review / "profile_twins.py",
            out / (case + ".none.ll"), out / (case + ".none.log"),
            runtime, driver, node, out / (case + "-twins")], check=True)
```

This separate binary counts entries into the ordinary function and returns from each version that takes unboxed parameters. A return status of zero means success. A nonzero status requires fallback. These counts include nested calls, so a failed outer call can repeat work already counted in its children. The diagnostic compiles a private copy and rejects a different serialized state. Only the original uninstrumented executable is timed.

The `direct_targets` diagnostic observes the original callee immediately before a direct call helper enters. It groups by guest function, phase, argument count, receiver and requested result. It captures the actual native identity even when generated code completes the call with no service. The `reference` group includes all reference-tagged targets, including handled conversions. Constructor helpers use a different signature and are excluded. Compare the native distribution to the service-only observations to determine which operations are handled by generated code. Do not add these two counts together.

The `ownership` counters in later diagnostics observe the original words at the out-of-line copy, clear and replacement helpers. Copy categories distinguish an incoming owner, an outgoing owner, both, or the same counted tag and pointer on both sides. A matching pointer does not prove that the name hint is unchanged. The clear categories count calls, including a separate category for ranges that contain at least one counted word. These are counts of the initial contents before any release.

For diagnostic builds from V60, [a separate logging patch](flow.diff) records the correspondence between a code generator block, its position in the LLVM block list and the instruction where a typed loop fell back. It changes no operation or program data. In a separate checkout apply the patch before building the compiler and set LUMEN_LLVM_LOG_BLOCKS=1 alongside LUMEN_VM_JIT_LOG for the unoptimized IR dump. The profiler inserts counters after all phi nodes and disregards blocks the backend did not emit. The flow list gives per-window counts by function and instruction offset. A bail restarts that instruction in general code. A refused edge could not obtain the next block’s required numeric kind. A retry attempts to rejoin typed code. The typed and general counts cover function entry and loop heads only. The latter can include both an initial entry and later visits.

The `variants` section of `calls.json` splits successful and failed returns by numeric implementation. The `direct_calls` list identifies the caller by its LLVM local ID and counts entries at each static call instruction to that implementation. A zero count can also mean that an earlier guard failed or that a branch was never entered. It does not show how often the guard was tested. Use counts from the same object and compiler log together. IDs can change between builds.

For V15 and later, `guards` records conditional branches from the caller's load of a specialization miss counter to the matching unboxed call in the unoptimized IR. The `start` and `line` values use one-based line numbers from the exact file identified by `ir_sha256`. For each comparison, `taken` counts the true arm, `skipped` counts the false arm and the `on_true` and `on_false` labels identify the destinations. Check which arm actually reaches the fallback. Some branches inside a check can rejoin before the final test. An ordinary call with no matching counter load might have no applicable specialization.

### Additional checkpoints

[checkpoints.mjs](checkpoints.mjs) generates a separate untimed copy of only the benchmark entry with additional output after selected operations. Its source guard requires each insertion site to match once. The rest of the bundle is copied without modification. Keep the original program for timing. The checker compares each checkpoint both structurally and as a serialized string, and compares the final state of both diagnostic runs with the original Node output. All states refer to the full serialization exposed by the harness. They exclude unexposed engine objects and transient values between checkpoints.

For the scene, the generator additionally locates the top-level typed-array tables initialized from object lengths. It emits each name, element count and every backing byte within the active range. The checker compares sizes and SHA-256 digests for a compact error report, then compares every byte and the serialized line. Keep this check even when both normal simulations and both renderer counters match.

After the last update the diagnostic also traverses the final state graph. The additional record counts arrays, ordinary records and visited values. Its preorder indices distinguish holes and explicit `undefined`, record repeated references, and identify signed zero and non-finite numbers. It stops on unsupported values such as symbol properties or Map and Set entries. This part targets the plain simulation state. It does not inspect a live renderer or compare every floating-point argument submitted to a drawing API.

```powershell
$review = 'docs/letssettlethis-llvm'
$root = 'target/lst-llvm'
$program = "$root/scenecheckpoints.js"
rtk proxy node "$review/checkpoints.mjs" make "$root/scene.js" $program
```

Run Node on that file and build and run it using the same workflow as the scene. Write both outputs as raw bytes. The diagnostic uses the larger scene heap limits for both workloads. The final comparison takes the original Node output, diagnostic Node output and one or more diagnostic native outputs.

```powershell
rtk proxy node "$review/checkpoints.mjs" check "$root/scene.out" "$root/scenecheckpoints.out" "$root/replay/scenecheckpoints.out"
```

### Drawing commands and uploads

[draws.mjs](draws.mjs) keeps the original simulator and replaces the benchmark's counting engine with a recording wrapper. It records the arguments in their original order, including layer descriptions, and snapshots texture and uniform bytes at the instant they are submitted. It validates chunk offsets, lengths, command totals and both final simulation states. It compares each line without rounding. A mismatch fails the command and prints counts and up to three examples per operation. This check is untimed. It does not open a window or an audio device.

```powershell
rtk proxy node "$review/draws.mjs" make "$root/scene.js" "$root/scenedraws.js"
# Run the additional entry under both Node and Lumen as for the checkpoint program.
rtk proxy node "$review/draws.mjs" check "$root/scene.out" "$root/scenedraws.out" "$root/replay/scenedraws.out"
```

### Complete update stream

[replay.mjs](replay.mjs) can combine the two diagnostic entries and also emit the serialized simulation state immediately after each update. This includes the fast-forward iterations before the timer starts and all the scene updates before drawing. The host writes a byte count and SHA-256 per update and a digest over all lines. It retains the first mismatching native state for inspection. It also splits the additional checkpoints and command records so both existing comparators work unchanged. The separate timing run still uses the original bundle.

```powershell
rtk proxy node "$review/replay.mjs" make "$root/scene.js" "$root/scene-replay.js"
# Compile scene-replay.js with the same larger hosted-console driver.
rtk proxy node "$review/replay.mjs" run "$root/scene-replay.js" "$root/node-stream" scene 770
rtk proxy node "$review/replay.mjs" run "$root/replay/scene-replay.exe" "$root/lumen-stream" scene 770 "$root/node-stream"
rtk proxy node "$review/checkpoints.mjs" check "$root/scene.out" "$root/node-stream/checkpoints.out" "$root/lumen-stream/checkpoints.out"
rtk proxy node "$review/draws.mjs" check "$root/scene.out" "$root/node-stream/draws.out" "$root/lumen-stream/draws.out"
```

Use fresh output paths. For the village use the corresponding village bundle, `village 700` and the checkpoint comparison only. The optional fourth argument `checkpoints` in the make command omits the per-update stream. Specify 0 as the number of updates in that case.
