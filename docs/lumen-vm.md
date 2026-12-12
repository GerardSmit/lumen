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
- `GcBox<T>` (`repr(C)`: header then `T`), `Gc<T>` (one pointer, `Clone` = strong increment),
  `WeakGc<T>`, `Ref` / `RefMut` with the borrow state in the header, `BorrowError`,
  `BorrowMutError`.
- `trait GcPayload: Sized + 'static`:
  - `fn trace(&self, v: &mut Visit<'_>)`: report every edge, typed `strong` / `weak` /
    `guarded(target, guard)` (the edge kinds of `lumen_common::cycle::Edge`).
  - `fn clear(&mut self)`: drop the payload's references (the object is garbage).
  - Slot-class description for inline tails (JS uses inline property / element slots; other
    payloads use none).
  - Optional fast teardown hook (JS `drop_in_box`), and an optional "last strong but one" hook
    (JS's `FN_PAIR_FLAG` stays implementable through it).
- Collector scratch (`gc_internal`) lives in the box, not in the payload.
- Slab heap: chunks, free lists per slot class, trim / release, Windows reserve / commit,
  `absorb`, enumeration of live boxes.
- `GcState`: per-thread heap state with explicit `take` / `put` so Python can move it with the
  GIL (its `TlsBundle`) and JS coroutine workers can enter it.
- Deferred drop (bounded recursion depth, pending queue), counters (`LiveCount`, `HeapStats`).
- Layout constants for the JIT (`GC_VALUE_OFFSET` etc.) derived per `T`.

### `collect`
- `fn collect<T: GcPayload, H: CollectHost<T>>(host: &mut H, heap: &mut ...) -> Stats`.
- Phases: count internal edges over every live box (scratch in the box header), roots
  (`strong > internal`, plus `host.extra_roots`), mark (strong edges; guarded edges once their
  guard is marked, to a fixpoint; weak edges never), `host.weak_pass(is_dead)`, finalizers
  (`host.finalize(garbage)` then a resurrection recheck), then clear every garbage payload while
  holding it, drop.
- `CollectHost<T>`: `extra_roots`, `extra_edges` (side tables, JS scopes), `weak_pass`,
  `finalize`, `evict(garbage)` (side tables keyed by address), `after_sweep`.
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
