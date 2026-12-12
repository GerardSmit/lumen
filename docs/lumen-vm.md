# lumen-vm: the shared VM core

Lumen runs several languages (JavaScript in `crates/lumen`, Python in `crates/lumen-py`, Luau in
`crates/lumen-luau`). Until now each engine had its own heap, collector, strings, containers,
frames and coroutine machinery. `crates/lumen-vm` is the one implementation of those pieces;
each language keeps only what is its semantics.

| Shared (`lumen-vm`) | Per language |
|---|---|
| Object heap: `Gc<T>` boxes, slab allocator, refcount header protocol, weak handles, deferred drop, heap counters, per-thread heap state with park/unpark | The object payload type `T` (JS `Object`, Py `Object`, Luau `LuauObj`) and its `GcPayload` impl |
| Cycle collector driver: internal-edge counting, roots, mark with strong / weak / guarded (ephemeron) edges, host weak pass, finalizers with resurrection check, clear + sweep, generational schedule | `CollectHost` impl: side tables, extra roots, finalizer semantics (`__del__`, WeakRef callbacks) |
| Value layout contract and NaN-box packing (`PackSpec`), the JIT layout descriptor | The `Value` enum and its tag table |
| String core: refcounted byte buffer header, in-place append, cons ropes, views, cached hash | Encoding layer: JS UTF-8 + UTF-16 index (`LStr`), Py code-point index, Luau raw bytes |
| Containers: ordered hash map with pluggable hash / eq (slow-path re-entry), dense array storage (packed, holes, f64 mirror), hidden-class shapes generic over key | Which container a language object uses and its semantics (JS props + attributes, Py dict order + version tags, Luau array/hash split + metatables) |
| Execution: frame pool, handler stack + unwind, frame-based suspension (`Coroutine`, `Resume` / `Suspend`), tier state machine, OSR / exit-word protocol, `JitFrame` header, inline-cache pages, shared register bytecode + dispatch loop (`Lang` trait), shared JIT front end for core ops | Compiler to the shared bytecode, extension ops and their handlers, slow paths (coercion, metamethods, dunder protocol), IC state semantics, JIT lowering of extension ops |

`lumen-codegen` stays its own crate (target-neutral SSA IR and backends); `lumen-vm` holds the
VM side of the JIT contract. `lumen-common` stays OS-free algorithms; `lumen-vm` may depend on
it, never the reverse. `lumen-bind` stays the native declaration layer every host implements.

## Decisions

- **One heap design, refcounted.** `Gc<T>` keeps the JS header protocol (`u32` strong, `u16` weak,
  `u16` borrow, sticky saturation) and its slab chunks. Refcount death stays deterministic,
  which Python's `__del__` / weakref semantics need. The tracing roadmap of `docs/gc.md` moves
  here and must keep a deterministic-death mode for Python.
- **One payload type per language and heap.** A language with several object kinds uses an enum
  payload (as Py's `Kind`). JS scopes (`Env`) are a second node kind the collector reaches through
  `CollectHost` until they move onto the heap.
- **No shared `Value` enum.** Variant sets differ (JS `Undefined`/`Sym`, Py `NotImplemented`, Luau
  `Vector`). Every language's `Value` follows one layout contract instead: 16 bytes, tag byte at
  offset 0, payload at offset 8 (also on 32-bit hosts), one-word refcounted handles. Packing to
  8-byte NaN-boxed slots is generic over a per-language tag table.
- **One shared bytecode and interpreter loop, extended per language.** A register instruction set
  in `lumen_vm::bytecode`: core ops every language shares (moves, constants, number arithmetic and
  compares with a per-language slow path, jumps, calls / returns / tail calls, closures and
  upvalues, numeric and generic loops, handler push / pop, yield / resume, table get / set with IC
  slots) plus an extension opcode range each language fills with its own ops (JS `typeof` / spread
  / private names, Py `__add__` dispatch / `with` / comprehension helpers, Luau `NAMECALL` /
  `FASTCALL` / metamethod ops). One dispatch loop is generic over a `Lang` trait (value type, slow
  paths, extension-op handler); monomorphized per language so the slow-path calls inline. The
  JIT front end is shared the same way: one translator for core ops, a per-language hook for
  extension ops, all over `lumen-codegen`.
- **Performance gate.** No language may get slower. JS moves onto the shared loop only when its
  benchmarks (`cargo bench -p lumen --bench engine`, the v8-v7 / Octane / ARES-6 scripts) are on
  par with the baseline recorded at `54992c94`; until then its current loop stays. Python moves
  when its corpus timings are on par or better. Each step records before / after numbers.
- **Coroutines are frame-based.** `exec::Coroutine` parks frames on the heap (as the JS bytecode
  tier's `VmCoro` and Python generators do). JS's OS-thread `ThreadCoro` stays in `crates/lumen`
  as the tree-walker's fallback only.
- **No copies.** Code moves from an engine into `lumen-vm`; the engine then uses it (type aliases
  such as `pub type Gc = lumen_vm::heap::Gc<Object>` keep call sites unchanged). Never leave two
  implementations.

## Modules and their contracts

### `heap`
- `GcBox<T>` (alias `ObjCell<T>`; `repr(C)`: `u32` strong, `u16` weak with `WEAK_FLAG`, `u16`
  borrow, then `T` at offset 8), `Gc<T>` (one pointer, `Clone` = strong increment),
  `WeakGc<T>`, `Ref` / `RefMut` with the borrow state in the header, `BorrowError`,
  `BorrowMutError`. Strong and weak counts saturate (sticky). `GcBox::<T>::VALUE_OFFSET` /
  `STRONG_OFFSET` / `WEAK_OFFSET` / `BORROW_OFFSET` are the JIT layout constants; JS pins them
  with `const` assertions.
- `unsafe trait GcPayload: Sized + 'static`:
  - `fn trace<V: Visitor<Self>>(&self, from, limit, v) -> Option<usize>`: report edges at
    positions `from..from + limit` (head edges at `from == 0`), typed `strong` / `weak` /
    `guarded(target, guard)` (the edge kinds of `lumen_common::cycle::Edge`) or `reach`
    (uncounted, keeps the target reachable: JS's promise resolver pair). Returns where to resume,
    so a huge payload is marked in bounded steps. `Visitor` is monomorphized per phase.
  - `fn clear(&mut self)`: drop the payload's references (the object is garbage).
  - `fn sweep_weak(&mut self, is_garbage)`: drop weak / guarded edges into the garbage.
  - `SLOT_SIZES` / `SLOT_ALIGN`: slot classes with inline tails (JS: inline property / element
    slots; default: the bare box only). Checked at compile time.
  - `unsafe fn drop_in_box` (JS fast teardown) and `LAST_BUT_ONE` + `unsafe fn last_but_one`
    (called as a box carrying `WEAK_FLAG` drops to one strong reference: JS's `FN_PAIR_FLAG`).
  - `SCRATCH_OFFSET`: where the payload keeps the collector's `GcScratch` word. The scratch is
    owned and typed by `lumen-vm` but sits in the payload's padding: the header is the 8-byte
    JIT contract (value at offset 8), and a field after the payload would cost 8 bytes per JS
    object.
- `Heap<T>`: the slab (256 KiB size-aligned chunks, one class-wide free list per slot class,
  trim / release, Windows reserve / commit, `absorb`, live enumeration, purge after refcount
  frees) and its `RealmCounters` (`LiveCount`, chunks, coroutine time; `HeapStats` reads them
  from any thread). `unsafe fn new`: a heap must not move once it allocated.
- `thread_state!`: declares the per-thread binding of a language's heap state type (`with`,
  `take` / `put` so Python can move it with the GIL, `swap` so JS coroutine workers enter their
  driver's heap, `handle`, `alive`).
- Deferred drop: bounded recursion depth, one pending queue for every payload type.

### `collect`
- `fn collect<T: GcPayload, H: CollectHost<T>>(heap: &Heap<T>, host: &mut H) -> Stats`.
- Phases: count internal edges over every live box (scratch in the box), roots
  (`strong > internal`, plus `host.extra_roots`), mark (strong edges; guarded edges once their
  guard is marked; weak edges never; host node kinds through `mark_step` and conditional edges
  through `fixpoint`, to a fixpoint), `host.weak_pass`, hold the garbage, `sweep_weak` on
  reachable weak holders, finalizers (`host.finalize(garbage)` when `H::FINALIZES`, then a
  resurrection recheck over payload edges), `evict_all` / `evict`, clear every garbage payload
  while holding it, drop, trim.
- `CollectHost<T>` (every hook optional): `count_node` / `extra_edges` (side tables, JS
  scopes), `extra_roots`, `trace_node`, `mark_step`, `fixpoint`, `weak_pass`, `finalize`,
  `evict_all`, `evict`, `after_clear`, `after_drop`, `after_sweep`, `reset_scratch`,
  `record_parents`. `Counter` / `Marker` are the visitors a host feeds edges to.
- Generational schedule from `lumen_common::cycle::Generations`.

### `value`
- `ValueLayout` contract (size 16, tag offset 0, payload offset 8) with compile-time checks a
  language applies to its own enum.
- `PackSpec` (per-language tag table) and `Packed<P>` (8-byte NaN box, canonical NaN, 48-bit
  payload, handle words taken / cloned / dropped through the spec).
- `ObjectLayout` / JIT layout descriptor struct: offsets a language exports for its JIT front end.

### `string`
- `StrCore`: one-pointer refcounted header (`strong`, `len`, `cap` + flag bits) followed by bytes;
  in-place append when unique, cons ropes (lazy flatten, iterative drop), views of large roots with
  compaction, cached hash, ASCII hint. No encoding assumptions.
- Encoding layers on top: `Utf8` (valid UTF-8 with `lumen_common::smuggle` surrogates; JS adds its
  UTF-16 unit index, Python its code-point index), `Bytes` (Luau, arbitrary bytes).
- Header offsets for the JIT.

### `table`
- `OrderedMap<K, V>`: insertion-ordered compact hash map (entries + index, tombstones, linear scan
  for small maps), hash supplied by the caller, equality through a callback that may return
  "needs slow comparison" candidates (Python `__eq__` re-entry), cursor-based iteration that
  survives removal of the current entry (Lua `next`).
- `DenseArray<S>`: packed slots, holes, f64 numeric mirror (from JS `DenseBuffers` / `PackedVec`).
- `Shapes<K>`: hidden-class transition tree with index above a threshold and owned mode (from JS
  `props/shapes.rs`), generic over the key type.
- Small thin vectors (`EntryVec`, inline / shared / owned modes) if a second user needs them.

### `exec`
- `Pool<T, CAP>` / `FramePool<V>` (pooled slot and stack buffers), `Handler` (`catch_pc`,
  `stack_depth`; for a register VM the register / call-info level of a protected call),
  `HandlerStack`, and `unwind(frames, exc) -> Result<catch_pc, exc>` over the language's
  `FrameOps` view of its frame stack (`SingleFrame` for one stack-VM frame).
- `Coroutine<F>` state machine (`Created` / `Suspended` / `Running` / `Done`, frame kept in place
  while it runs), `Resume<V>` / `Suspend<V>`, `Body` (deliver a signal → run with a pending
  throw, or finish unrun; release), `begin` / `park` / `finish` for drivers that move the frame
  out, and `Resumable`, the driver contract every coroutine kind implements.
- `tier`: `TierCounters` (call / backedge counters, `FS_*` states, generation), thresholds and
  `MAX_COMPILES`, `note_deopt`, `Starvation` backoff, `CompileSlot` (background compile result),
  `Eviction` epochs and pins; exit-word codec (`exit`, `exit_kind`, `exit_pc`), `STATUS_*`,
  `SAFEPOINT_BUDGET`, and the `repr(C)` `JitFrame<V, H, C, T>` header with the language's tail `T`.
- `IcPages<S, WAYS>`: lazily allocated per-site cache pages, way stepping and LRU insert, generic
  over an `IcSlot` state.
- `depth_ceiling` / `over_depth`: the call-depth guard over `lumen_common::stack`.

### `bytecode`
- Register instruction encoding (32-bit words, wide forms), core op set, extension op range,
  constant pools, line / pc tables, IC slot numbering.
- `trait Lang`: value type, number fast-path checks, slow paths per core op, extension-op handler,
  call protocol for natives.
- `run<L: Lang>(frame)`: the dispatch loop, built on `exec` frames, handlers and coroutines.
- `jit`: core-op translator to `lumen-codegen` IR, unbox / guard / exit, OSR, refcount and
  string / dense-array lowering; `Lang::lower_ext` for extension ops.

## Phases

1. **Base (now).** Each module above is extracted from `crates/lumen` into `lumen-vm`, made generic,
   and JS switched to it through aliases. Python and Luau are not touched yet.
2. **Shared bytecode.** `bytecode` module and loop; Luau compiles to it first (no legacy loop to
   match), then Python, then JS behind the performance gate.
3. **Ports.** Python moves onto `lumen-vm` (heap, collector, strings, `OrderedMap` for dict); JS drops
   whatever duplicates remain. Luau's runtime is built on `lumen-vm` from the start.
4. **Conformance.** Luau's own conformance scripts (`tests/conformance/*.luau` of the upstream
   repository) run unmodified; JS keeps test262, Python keeps its corpus and CPython tests.

## Working rules for the extraction

- Follow `CLAUDE.md` (reuse before writing, no copies, shared crates, safety rules).
- Behaviour and performance of JS must not change: the moved code is the same code, generic.
  Keep `#[inline]` attributes, layouts, and JIT offset constants; add `const` assertions where a
  layout became generic.
- Build and test with the `fast` profile or debug, never fat LTO; run tests under `timeout`.
