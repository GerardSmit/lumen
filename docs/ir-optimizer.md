# Shared IR optimization

A frontend lowers its operations to typed SSA in `lumen-codegen`. The optimizer
runs before instruction selection and register allocation. The same IR passes
work on code from the VM and on functions built directly with `FunctionBuilder`.
Bytecode interpretation does not construct this IR.

## Choosing a level

Set `LUMEN_OPT_LEVEL` before starting the process. The VM JIT and native WebAssembly
compiler default to `balanced`. The shared VM native image compiler defaults to
`size`. The override is read once per process. An unknown value emits a warning
and leaves each default in effect.

When the VM JIT compiles in the background, a function of at least 400 IR
instructions may first be published with `fast` and then optimized again with
`balanced` once the quick code has proved warm.

| Level | Work performed |
| --- | --- |
| `fast` | Simplify branches and block parameters, fold constants, eliminate duplicate expressions and guards, reduce integer operations, forward local memory values and remove dead code. |
| `balanced` | Also narrow exact integer values, forward across blocks, hoist loop invariants, unroll small loops, version guarded loops, sink computations to exits and simplify control flow. |
| `speed` | Add integer ranges and known bits, induction analysis and strength reduction, memory merges at joins, private field promotion, small integer if-conversion and opt-in SIMD packing on supported targets. |
| `size` | Use range analysis, private field promotion, loop-invariant motion, control-flow cleanup and common memory facts at joins. Skip loop cloning, derived induction variables, exit duplication and SIMD packing. |

`LUMEN_VM_JIT` controls **when** to compile. It stays independent of the IR level.
For example, to force a first-call JIT compile with detailed diagnostics in PowerShell,

```powershell
$env:LUMEN_VM_JIT = "eager"
$env:LUMEN_OPT_LEVEL = "speed"
$env:LUMEN_OPT_STATS = "1"
cargo run --profile fast -p lumen-js --bin lumen -- example.js
```

With `LUMEN_OPT_STATS=1`, stderr records each pass, elapsed nanoseconds and
before/after instruction and block counts. A per-function ID joins these lines
to the optimizer total and the emitted code byte count where available. Times
exclude the diagnostic output itself. Collection is off by default and disabled
on WebAssembly hosts. Use `LUMEN_VM_JIT_DUMP=1` for the optimized SSA.

To compare compilation overhead, unset the diagnostic variables, vary
`LUMEN_OPT_LEVEL` between processes and run

```sh
cargo run --profile fast -p lumen-codegen --example optbench
```

The example reports medians of 11 batches on fixed functions, including
arithmetic, guards, loops and a memory copy. It times optimization alone and
optimization plus x86-64 code generation. Input construction, cloning and
verification are outside the timed interval. Measure execution separately on
the actual application. A lower instruction count need not mean faster code.

### Example measurements

These are microseconds for optimization plus x86-64 emission on one Windows
11 machine (Ryzen 9 5900X, Rust 1.98.0, Cargo `fast` profile). The baseline
uses the optimizer at `e3393ba3`, unchanged in `91100715`. Each number is the
median of seven process runs in shuffled order. Other builds were active,
so small differences need another run on a quiet machine.

| Function | Baseline | Fast | Balanced | Speed | Size |
| --- | ---: | ---: | ---: | ---: | ---: |
| `arithmetic-2` | 18.44 | 16.00 | 17.77 | 20.85 | 17.14 |
| `arithmetic-300` | 1861.24 | 1316.92 | 1207.23 | 1434.38 | 1475.19 |
| `guards-8` | 49.03 | 43.31 | 35.51 | 52.87 | 43.30 |
| `guards-128` | 965.72 | 639.16 | 669.53 | 761.43 | 616.87 |
| `counted` | 33.19 | 24.62 | 24.03 | 35.05 | 27.28 |
| `unroll` | 61.26 | 21.58 | 48.01 | 46.66 | 19.39 |
| `copy-128` | — | 31.46 | 28.16 | 26.08 | 32.90 |

On `arithmetic-300`, Balanced reduced emitted code from 9,832 to 5,632 bytes.
On `guards-128`, all four levels proved the second check redundant and
emitted 2,201 bytes, down from 3,733. Balanced reduced the instruction
count from 772 to 515. On the new `copy-128` case, Speed packed the
snapshot's accesses, reducing 33 IR instructions to 17 and 202 code
bytes to 124.

Balanced spent less time than the baseline on every common example in
this run. The additional Speed passes cost more than Balanced on the
counted loop, where optimization alone took 17.20 instead of 9.16
microseconds. Choose a level using both compilation and execution time.

For a separate check on code shape, we dumped 34 eagerly compiled functions
from reduced versions of the [JS benchmark](js-benchmark.md) with the Size
pipeline. Control-flow cleanup reduced 9,403 IR blocks to 8,019 and 41,117
instructions to 39,733. The number of empty, parameterless forwarding blocks
fell from 1,209 to 57. Some targets already eliminate jumps during emission,
so the change in IR counts cannot be read as a runtime speedup.

In a separate test of private register and frame stores, the six-instruction
lookahead removed 23 of 5,167 stores across 34 compiled JS functions. The
number of loads stayed at 8,205. This comparison used the same iterator
lowering on both sides.

Run the larger scaling checks separately with

```sh
cargo run --profile fast -p lumen-codegen --example optbench -- --stress
```

The first two columns after the block count measure the switch's CFG
and its full clone, verify, optimize and verify sequence. The last two
time just parameter simplification on a chain in forward and reverse layout.

For a 4,096-target branch table, building a control-flow graph took about
316 microseconds after replacing repeated linear duplicate searches, down
from 4,610. Cloning the function, verifying it, applying Balanced and
verifying it again took 4,394 microseconds, down from 12,876. These figures
are specific to a synthetic high fan-out switch.

A second stress test passed one integer through 4,096 blocks, with a use
in each block. Simplifying parameters in reverse layout took 13.05 ms
with repeated alias walks and 0.274 ms with path compression. Forward
layout took 0.250 and 0.244 ms respectively. These are medians across
nine alternating runs of the parameter pass alone.

In the shared VM's bytecode folder, a reverse scan finds the next
surviving instruction when pruning jumps. With 16,384 side entries
jumping to a common exit, the median time to build and fold the
prototype fell from 79.8 to 2.26 ms. With a distinct source line per
entry, it fell from 83.3 to 2.70 ms. These are medians over seven
alternating trials with nine batches each. At eight entries both
versions took about four microseconds.

The VM JIT accumulates live registers from handler targets as the sets
grow. It also records each loop's last backedge and possible exits while
the control-flow graph is available. The table shows compilation time in
milliseconds, including native emission and installation. Each number is
the median of nine alternating runs on one CPU, with five compilations
per run in the fast Cargo profile. The test executes each generated
function and checks its result.

| Synthetic prototype | Earlier | Shared analysis |
| --- | ---: | ---: |
| 1 handler | 0.271 | 0.270 |
| 1,024 handlers | 20.13 | 18.43 |
| 4,096 handlers | 115.81 | 86.93 |
| 1 counted loop | 0.541 | 0.549 |
| 128 counted loops | 26.00 | 25.63 |
| 512 counted loops | 107.95 | 102.22 |

These stress tests isolate repeated scans. Ordinary small functions
have little of this work to remove.

## Compiler API

- `opt::optimize` selects `Balanced`, and `opt::optimize_for_size` selects
  `Size`. These library calls ignore the environment. Drivers can use
  `OptLevel::configured_or` to honor the process override.
- `opt::optimize_with_level` uses host SIMD capabilities. Cross-compilers use
  `opt::optimize_for_target` with an explicit SIMD capability.
  `opt::optimize_verified` checks the input, shares its control-flow graph
  with the optimizer and independently checks the output. Passes reuse
  dominance and natural loops until control flow changes.
- `target_codegen::compile_aot_owned` consumes unoptimized IR, runs the
  selected pipeline once and hands the function to the target backend.
  Native image reproducibility checks still compile independent decodes.
  `compile_aot` keeps the borrowed-input API and the compact policy.
- The [LLVM backend](llvm.md) uses the matching shared IR level by default
  for speed and size builds. `LUMEN_OPT_LEVEL` overrides just the Lumen
  passes. LLVM retains its own optimization and vectorization policy.
  An unoptimized LLVM build verifies the input and skips the shared passes.

## Passes

`pipeline` in `opt.rs` runs these in order. A level skips what its row above does
not list, and `LUMEN_OPT_STATS=1` names every pass that ran.

| Pass | Where | What it does |
| --- | --- | --- |
| `reducible` | `reducible.rs` | Copies blocks so a cycle with several entries (native code that resumes inside an inner loop) has one header. |
| `scalar` | `opt/scalar.rs` | Private scratch fields become SSA values. |
| `invert`, `params`, `narrow`, `gvn` | `opt.rs`, `opt/sets.rs` | Branch inversion, block parameter cleanup, F64 parameters that are integers, value numbering. `sets` records which small integers (dynamic tags) a value may be on a path. |
| `thread`, `implied` | `opt/thread.rs` | Jump threading: a way that decides a branch gets a copy of the block without it, and a test that a later one implies is removed. |
| `counters`, `integers`, `whole` | `opt/induction/counter.rs`, `opt/integers.rs` | Numbers that stay integers are carried in I64 (or I32 loop control) instead of F64. |
| `unroll`, `licm` | `unroll.rs`, `licm.rs` | Full unrolling of small constant loops and invariant motion. |
| `forward`, `reload` | `opt.rs`, `opt/reload.rs` | Forward stored and loaded values. `reload` versions memory per alias class, so it also works across joins and loops. |
| `version`, `settle` | `version.rs`, `settle.rs` | A loop gets a fast copy that assumes its invariant guards. Guards that then hold on every iteration move to the dispatcher. |
| `promote` | `promote.rs` | Words of private memory that a loop writes live in values while it runs, and are stored on every exit. |
| `unpack` | `opt.rs` | An I64 parameter that only carries the bits of an F64 becomes an F64. |
| `induction`, `ranges` | `opt/induction.rs`, `opt/ranges.rs`, `opt/ranges/floats.rs` | Recurrences, intervals and known bits over the dominator tree, also for integers held in F64 values. Nothing is assumed about a vector. |
| `vectorize` | `opt/vector.rs` | Packs adjacent packable stores (`speed`, SIMD targets). |
| `sink`, `flow`, `dce`, `gather`, `compact` | `opt.rs`, `opt/flow.rs`, `opt/gather.rs` | Sink computations to exits, clean up control flow, remove dead code, merge a run of invariant tests that leave to one place into one. |

## Shared bytecode optimizations

The interpreter, JIT and native image compiler all consume the shared VM's register
bytecode. Set `LUMEN_VM_BC_DUMP=1` on a native host to inspect verified
register instructions, register counts and word counts before and after folding.
A frontend can opt into these transformations before native lowering.

- `PendingLocals::analyze` follows uninitialized locals until a definite store.
  The frontend reports resets and control-flow edges. JavaScript uses it for the
  temporal dead zone, including fused arithmetic assignments. Exception
  handlers start with every potentially uninitialized slot marked. Unknown
  edges or exhausted analysis budgets retain checks.
- `Builder::fold_with_copies` adds short-range copy forwarding to constant folding.
  It forwards operands into arithmetic, field access and conditional branches.
  It also writes single results directly to the destination of an adjacent move.
  Discarding an unused temporary copy leaves its producer and any effects
  intact, including a call's arguments, return count and exceptions.
  Only use it when temporary lifetimes are unobservable and local bindings are
  stable between adjacent copies and loads on one source line. Branch targets,
  clobbers, observable operations and other live uses prevent removal.
- `Builder::fold_with_private_locals` lets the VM reuse a source register
  through a short sequence of field reads and writes, indexed accesses and
  arithmetic. A frontend must guarantee that callbacks cannot reassign
  those slots. JavaScript stores captured variables separately. A failed
  proof leaves the original copies and operands intact. A move back into
  the original temporary is redundant even across handler setup when
  the normal edge has no other entry and the source line is unchanged.
- Exception edges overwrite only the catch register. Ordinary edges to
  the same code preserve it. An unrelated catch later in a function
  need not keep earlier temporaries alive. A reverse scan includes side
  entries and chains of backward jumps when determining where a handler
  could already be installed. `Lang::fold_ext_defines` lets an extension
  tell the folder which results it always replaces on normal completion.
  A potential write alone cannot prove the previous value dead.
- `Lang::fold_ext_idle` lets a frontend prove that a specific extension has
  no effect after a known producer. JavaScript uses this for an in-place
  string append when the preceding operation cannot produce a string.
- Adjacent field and indexed reads share a dispatch arm. Each read still
  materializes its value and observes its own breakpoint and slow path.
  JS and Luau use the VM's read-only borrow check to copy plain values
  from tables. The probe must finish before calling a getter, a metamethod
  or any other code that can mutate or collect the object.
- The JIT and AOT pass already decoded catch targets and frame-relative
  exception slots to the VM's handler stack. Pushing and popping handlers
  cannot call the language or move the register stack. Throwing instructions
  still preserve live registers and use the ordinary unwinder.
- JS uses the shared `ExtJit::Leaf` path to step an encoded iterator.
  The frontend declares which slots can change. If the iterator needs
  the full protocol, the leaf declines without changing the slots and
  execution resumes at the same index.
- JS can run a compiled class constructor through the same shared
  VM entry as a function. Derived bodies keep `this` and `new.target`
  in their activation environment. They return a raw value through
  the ordinary VM return instruction. JS applies the constructor
  completion rules after leaving the body's exception handlers.
- The shared JIT predicts nonnumeric operands from literals, comparisons,
  moves and chains of additions. A single forward pass over the existing
  control-flow edges uses the liveness buffer before liveness starts.
  An incoming nonnumeric value at a join favors the language's ordinary
  arithmetic path. Register overwrites end the prediction. Both operands
  are still checked at runtime. This avoids repeated numeric guard failures
  for string concatenation in a native image that cannot recompile.
- When a native image must box an IEEE arithmetic result and the input type
  is unknown, the VM can split the path by tag. Two numbers use native
  arithmetic. A tag miss runs the language operation once and rejoins in
  the same result slot. This also covers a value returned immediately from
  a function. Intermediate numeric results can stay in SSA registers.
- `Lang::add_borrowed` lets the VM try non-numeric addition before cloning
  operands for the slow path. JS and GDScript opt in for plain string
  operands. JS also joins short strings to exact decimal integers with
  `Utf8Str::concat_integer` after checking the site's update semantics.
- `Lang::NATIVE_LEAVES` enables a single-result built-in path shared by
  the interpreter and the JIT and AOT call helper. `Lang::native_leaf`
  receives borrowed arguments and the live callee. It may decline without
  side effects. A successful call must complete without running user code,
  polling, suspending, raising or moving the stack. JS uses the path for
  ordinary Map and Set reads and inserts after checking the actual function,
  collection kind, realm, depth, debugger, profiler and pending poll. Proxies
  and incompatible receivers use normal dispatch and its error frames.
- `NumericLeaf` caches a bounded plan on the prototype for numeric returns
  and simple guarded expressions. JS and Luau enable `Lang::DIRECT_LEAVES`.
  Once decoding rules out a numeric plan, the interpreter can skip
  subsequent attempts on the same prototype.
  The VM can evaluate a small recursive branch on a fixed stack when the
  language confirms every live callee binding, or the call is of `Op::Running`,
  the function that runs. Its native helper also checks
  the currently called prototype. `CallBudget` limits both depth and total
  entries before the next poll. Missing inputs, mutations, non-numeric
  arguments, debugging or insufficient budget fall back to ordinary calls.
  The evaluator preserves call order and never memoizes results.
  `eval_numbers` accepts unboxed
  inputs. JavaScript uses it while walking packed numeric arrays and
  releases the borrow before polling or invoking user code. Short arithmetic
  arrows in `map`, `filter` and `reduce` use the ordinary method call so the
  builtin can prepare the callback instead of duplicating a loop in its caller.

The shared runtime also provides `lumen_common::sort::try_sort_by`, a stable
merge sort for fallible or inconsistent comparisons. JavaScript arrays and
typed arrays supply their own comparator and coercion rules. Python uses the
same implementation for user comparisons, polling through its own `__lt__`
path. On a comparison error the sort stops and retains every value.

`lumen_common::float::exact_u32` tests whether a floating-point index is
an exact unsigned integer. Each language then checks its own bounds and
index origin. `IntegerBuffer` and `push_short_fixed` supply
decimal digits for JS and Luau. The frontend controls signed zero,
exponents and non-finite spellings.

The module also supplies `trunc_i32_wrapping` and `fmod`. Use these only
where conversion truncates and wraps modulo 2³² or the remainder uses the
dividend's sign. Floor remainder, checked conversions and saturating casts
have different semantics.

`lumen_vm::exec::FieldCache` uses the same bounded associative cache as
virtual calls. A field lookup checks both shape and the complete property
name. The cache owns its keys, so a new compilation can reuse an allocation
without inheriting a stale slot. Frontends still check live descriptors,
prototype validity and access rules.

`DenseStorage::read` looks up a packed element, a coherent numeric mirror
or an authoritative descriptor slot. A hole in the numeric mirror still
needs the slot lookup. The language owns descriptor and prototype checks.

`Lang::BRANCH_FEEDBACK` is on by default for JIT-capable frontends and
can be disabled independently of `Lang::KIND_FEEDBACK`. Core conditional
jumps use two saturating counters in the same table as read kinds.
The first sample allocates one byte per bytecode word. Reading an
unsampled profile and loading a native image require no table.
`ProtoJit::feedback_table_bytes()` reports this allocation separately
from any call-target feedback.
The JIT can mark an exclusive successor
cold after fifteen outcomes in one direction with none in the other.
Joins, entries and loop headers keep their static layout. Both branches
still execute normally when their conditions hold. Native images ignore
these process-local counters.

The VM suppresses JIT-only samples when dynamic compilation is disabled. Normal
property caches still work. [Native image loading](aot.md#shared-vm-languages)
covers the optional live field cache shared by the VM and its frontends.

## Contracts for frontend authors

Use `FunctionBuilder::guard`, `guard_in_bounds`, `index_from_f64` and
`scaled_addr` for checked indexing. A failed conversion or bound branches
to the caller's slow path. Exact signed I32 values carried through F64 can
recover their original SSA value. A VM language using the packed number
layout can share the tag check and NaN canonicalization in `PackLayoutInfo`.
The language still owns coercions, property or prototype semantics, array
holes, representation checks and any required lifetime or GC barriers.

The optimizer treats unknown memory effects conservatively. Specify alias
classes, cell widths and call effects only when the runtime guarantees them.
The following opt-ins require stronger guarantees.

- `MemFlags::writeback()` marks valid writes to private memory. The VM
  uses it for frame and register storage. The optimizer skips an unchanged
  write when the same SSA value is known at the same address, access
  width, type and alias class. Calls and writes invalidate facts for
  memory they may change, including the rest of a tagged cell. Pointer
  arithmetic can be folded into offsets only when it preserves those
  cell boundaries. The final dead-code pass also drops a store when a
  later private store replaces it completely before any observation. It
  looks ahead at most six instructions and stops at loads, calls, branches
  and possible traps.
  Stores with barriers or other visible effects must keep the default.
- `MemFlags::scratch()` identifies a private field of an entry pointer.
  The field must be valid and its final contents unobservable even on
  traps. The pass proves there is a reaching store on every read path
  and rejects escaping pointers and partial overlaps. It can replace
  fields with SSA parameters across branches and loops. General heap
  allocation, refcounts and calls remain observable.
- `MemFlags::packable()` allows exact adjacent accesses to plain, valid,
  non-atomic memory to form an unaligned 128-bit access. The pass checks
  lane order, use counts, aliasing and intervening effects. It never
  reads extra bytes or speculates past a guard. `copy_words` marks its
  guarded snapshots this way and reads the whole source before writing.

All levels check the latest dominating comparison during value numbering.
For example, after a successful unsigned `x < 100` guard, `x < 256` in
the same ordering is redundant. Speed and Size additionally track
ranges and known bits. In particular,
a signed loop test justifies removing an unsigned bounds check only with a
proof of compatible signs and no counter wrap. Traps retain the first
failing code. The differential tests compare optimized and original results,
traps and observable memory. Run `cargo test --profile ci -p lumen-codegen --lib`
and raise `LUMEN_CODEGEN_SEEDS` for more randomized native tests.

## Roadmap coverage

The identifiers below refer to the [historical RyuJIT comparison](jit-optimizations.md).
Core IR optimizations apply to any frontend using the pipeline. Interpreter
and JIT hooks are opt-in where semantics depend on a language.

| Items | Current implementation and limits |
| --- | --- |
| T1, T2 | Whole-prototype compilation, loop entry from the interpreter, trace policies and shared exits grouped by the live register signature. Resume and throw paths still need precise VM state. |
| T3, T4, B6 | Call targets, read kinds and branch direction inform the shared JIT. Native backends rotate loops and move cold paths after normal exits. Register allocation weights references by loop depth. There is no global edge-frequency solver or iterative layout search. |
| T5, T6 | Relocatable AOT caches inspect live state at runtime. There is no serialized cross-run training profile. Identity checks, epochs and exit feedback remain necessary when a binding can change. |
| J1, J4 | The translator tracks numeric and boolean representations across merges, guards speculative operations and materializes live results on exits. Integer specialization depends on the frontend's numeric model. |
| J2, J3 | The shared translator can inline small guarded callees or splice eligible bodies. Call-site identity and frontend frame rules constrain eligibility. Numeric plans provide a separate interpreter path. |
| J5, J6 | Private scratch fields can become SSA values. Last-use transfers and borrowed operands eliminate some retains. Arbitrary heap objects, escaping references and finalizers require language and collector proofs. |
| J7–J10 | Intrinsics and typed operations have shared lowering. Single-result native leaves have a guarded call path. Coercion, property lookup, exception scope and switch semantics remain frontend responsibilities. Unsupported operations can resume in the interpreter. |
| G1, G2, G12 | Value numbering, dominated assertions, alias-aware load forwarding, elimination of unchanged or overwritten private stores and path-sensitive guard simplification. Unknown effects invalidate memory facts. |
| G3–G8 | Shared natural loops, invariant motion, ranges, induction analysis, bounded unrolling and versioning. The pipeline skips unsupported shapes and enforces growth limits. |
| G9–G11 | Copy forwarding, sinking, jump threading, merging, and small integer selects. General pressure-driven duplication and arbitrary tail merging remain open. |
| B1–B5, B7 | Backend-specific containment, emission, frame construction and alignment remain target dependent. Small snapshot copies and eligible SIMD packs use common IR. The shared allocator uses live intervals and call saves. Full interval splitting remains open. |
| B8 | The WebAssembly emitter reuses locals for disjoint live intervals. The browser controls native layout. |

The [JavaScript comparison](js-benchmark.md) measures the interpreter and
compiled programs separately. Use the IR statistics and compile-time benchmark
above to isolate the cost of the compiler passes.
