# C# (CIL) on Lumen

Design and status of `crates/lumen-cil`. The plan and phases are in [csharp-plan.md](csharp-plan.md), the base
class library decision in [csharp-corelib.md](csharp-corelib.md); the shared VM is [../lumen-vm.md](../lumen-vm.md).

The source language is IL: Roslyn (the installed SDK) compiles C#, Lumen runs the assembly.

```
lumen-cil app.dll [args]          # or: lumen-cli --lang cs app.dll   (.dll picks C#)
LUMEN_CIL_DISASM=1 lumen-cil ...  # print the register bytecode of each method as it is translated
```

## Metadata: `cildec`

`crates/lumen-cil/src/metadata/` wraps [`cildec`](https://crates.io/crates/cildec) 0.1 (MIT, zero dependencies,
`no_std + alloc`, `forbid(unsafe_code)`, lazy and borrowing; PE, tables, heaps, signatures, IL decoding with
folded prefixes, EH clauses). Alternatives checked: `dotnetdll` (GPL-3.0, incompatible with Lumen's MIT),
`dotscope` (Apache-2.0 but a reverse-engineering framework with rayon, memmap and emulation: wrong weight and
not wasm-friendly), `clrmeta` and `climeta` (no IL bodies or no signatures). `cildec` is young (0.1.0); the
wrapper keeps every use behind `metadata/`, so replacing it touches one directory. Assembly bytes are leaked
(`cildec` borrows them); a hot-reload host replaces that with an arena.

- `assembly.rs`: one `Assembly`: names, member ranges, nesting, signatures, bodies, user strings, forwarders.
- `resolve.rs`: `Universe`: loaded assemblies; search path = application directory, then the shared framework
  (`<dotnet>/shared/Microsoft.NETCore.App/<ver>`, version from `*.runtimeconfig.json`); `TypeRef` resolution
  through nesting and `ExportedType` forwarders.
- `sig.rs`: owned `SigType` / `MethodSignature`. `il.rs`: `IlBody`.

## Module layout

| Module | State |
|---|---|
| `metadata/` | done for P0 (above) |
| `types/` | `TypeSystem`: `TypeId` / `MethodId` / `FieldId`, `TypeDesc` (kind, base, interfaces, fields, methods, `instance_slots`, `vtable`, `interface_map`, `statics`, `cctor` + `InitState`), `MethodDesc`, `FieldDesc`, `resolve_callee`. P0 fills names, kinds, member lists, static storage and `.cctor`; the rest is the shape P1 fills |
| `value.rs`, `heap.rs` | `Value` (below); `Obj { ty, data }` on the shared heap, `ObjData::{Fields, Method, Native, Cell}`, `GcPayload` with trace / clear |
| `translate/` | IL to register bytecode (below) |
| `extops.rs`, `arith.rs` | extension-op table and the numeric semantics of ECMA-335 III |
| `lang.rs`, `runtime.rs` | `impl Lang for Runtime`; type system, method values, `.cctor` running, output, entry point |
| `corelib/` | temporary internal-call table (`Console.Write` / `WriteLine`), .NET double formatting, `icalls_inventory` (generated, data only) |
| `exceptions.rs`, `translate/eh.rs` | exception handling (below) |
| `delegates.rs`, `async_rt.rs`, `translate/p15.rs` | P1-5, see *Delegates and async* below |
| `generics/` | P1-4, done for what the other areas allow: instantiated types, methods and fields (`types/inst.rs`), canonical shared code with run-time lookups and per-context code variants, constrained and static abstract calls (`dispatch.rs`), `typeof(T)` folding and dead-branch removal (`fold.rs`), variance and constraints (`constraints.rs`); design in the module doc |
| `bind.rs` | documented stub: the module each P1 area fills |
| `pinvoke/`, `corelib/natives/interop.rs` | P/Invoke into native libraries, callbacks, unmanaged `calli`, `Marshal` layout services; see *P/Invoke and native interop* below |

## Value model

`Value` is 16 bytes, tag at 0, payload at 8: `Null`, `I4`, `I8`, `R4`, `R8`, `NInt`, `Ptr`, `Str`, `Obj`, plus
internal `Func` and `Cell`, and a reserved `Bool` the layout contract requires (IL booleans are `int32`). `bool`,
`char` and the narrow integers are `I4` on the stack. `R4` and `R8` stay distinct. Strings are `Utf8Str` on the
shared string core for now (P1-1 decides). `NInt` carries the sign-extended value in an `i64`; P0 computes it in
64 bits, P1-6 narrows it to 32 for the CoreLib image (see `value.rs`).

Objects are `Obj { ty, ObjData::Fields(Box<[Value]>) }`: a type handle and one slot per instance field in layout
order. Inline slots in the box (`GcPayload::SLOT_SIZES`) are a later optimisation.

## Translator

One method at a time, lazily, on its first call (`Callee::Other` until then; `call_other` translates and
retries). Registers: arguments, then locals, then the evaluation stack (depth `d` is `S + d`), then a fixed call
window. The stack is tracked with exact IL types; `ldarg` / `ldloc` push aliases of the local's register, so
`ldloc; ldloc; add; stloc` is one instruction (an `stloc` retargets the defining instruction). Everything is
materialised at joins, so all paths agree. Backward-branch targets get an empty stack (ECMA-335 III.1.7.5).

- Unchecked `+ - * / %` on two operands of one type (`int32`, `int64`, `float32`, `float64`) use the core typed
  ops (`AddI32`, ...), and the signed compare-and-branches the core compares (`Lang::compare_fast` knows every
  numeric pairing). `int64` and `float64` are the JIT's `Int` and `Num` kinds. `ceq` / `clt` / `cgt` are `CMP`
  ops: their result is an `int32` 0 / 1, while the core compares would give the VM's boolean in native code.
- Everything else (`native int`, mixed operand types, unsigned and checked forms, bit ops, shifts, conversions,
  unsigned and unordered compares) is `ARITH` / `CONV` / `CMP` with a sub-op in the aux word, dispatching on the
  operands' tags. `ext_fast` runs them without frame bookkeeping.
- Covered: `ldc.*`, `ldloc` / `stloc` / `ldarg` / `starg`, arithmetic with `.ovf` / `.un`, `conv.*` (all
  `.ovf` forms), comparisons, `br*` / `switch`, `call` to static methods and internal calls, `ret`, `pop`,
  `dup`, `nop`, `ldstr`, `ldnull`, `ldsfld` / `stsfld` with `.cctor` triggering.
- The translator spills excess locals into the typed frame. For large direct static numeric calls
  with independent arguments, it can stage the values in order with `MoveTo`. `CallWide` stores the
  argument count in an auxiliary word. The callee can consume a large argument list through the
  VM's vararg area and `MoveFrom`. These wide windows use the interpreter. Complex evaluation
  stacks, handlers, debugging and suspended frames still have register limits.
- A conditional backward branch is a negated compare-and-jump over a `JumpBack`, so every loop
  ticks the tier counter and has a header the JIT enters at (OSR).
- Debugger locals: every argument and local is registered with `Builder::local` (`arg0`, `local0`, ...); the
  line table carries IL offsets.

## Extension-op ranges

| range | owner |
|---|---|
| `128..=159` | P0: typed arithmetic, conversions, comparisons, static fields (`ARITH`, `CONV`, `CMP`, `LDSFLD`, `STSFLD` used) |
| `160..=175` | P1-1 objects |
| `176..=191` | P1-2 value types and pointers |
| `192..=207` | P1-3 exceptions (`THROW`, `RETHROW`, `EH_ENTER`, `ENDFINALLY`, `ENDFILTER` used) |
| `208..=223` | P1-4 generics |
| `224..=239` | P1-5 delegates and async: `LDFTN` 224, `LDVIRTFTN` 225, `NEWDELEGATE` 226, `AWAIT` 227, `ASYNC_START` 228 (229, 230 reserved) |
| `240..=247` | P1-6 corelib intrinsics |
| `248..=253` | P1-7 tests |
| `254` | debugger trap; `255` is the VM's `BREAK` |

An area adds its ops inside its range and extends `extops::len` / `extops::name`.

## Decision: CoreCLR's System.Private.CoreLib, managed layout matched exactly

Mono is gone in .NET 12, so the library Lumen loads is the CoreCLR flavour of System.Private.CoreLib, the one
Microsoft's CoreCLR interpreter for wasm / iOS (src/coreclr/interpreter in runtimelab) also runs. That library
reads object and type layout from managed code (RuntimeHelpers.CoreCLR.cs: RawData, RawArrayData,
MethodTable), so the value model matches CoreCLR's managed view:

- An object reference is the address of `[MethodTable*][fields...]`. `heap::Obj` uses `repr(C)` with the
  MethodTable* as its first word, and the shared heap hands out stable addresses (objects never move, which
  suits Unsafe and pinning). The sync block word precedes the reference in CoreCLR and is only accounted for
  in BaseSize.
- Arrays are [MethodTable*][uint Length][uint Padding][data]; MethodTable.BaseSize is 3 * 8 for an SZ
  array and ComponentSize (low 16 bits of Flags) the element size.
- Every type owns a real MethodTable record (	ypes/method_table.rs, offsets asserted at compile time):
  Flags, BaseSize, InterfaceCount, ParentMethodTable, AuxiliaryData, ElementType / PerInstInfo,
  InterfaceMap, the nullable fields. Lumen's side data (	ype_id, then TypeDesc) follows the CoreCLR part of
  the record, so an object reaches its TypeDesc with two loads.
- State today: records exist for every loaded type (TypeDesc::mt, parent set on demand, category flags, minimum
  BaseSize), objects carry the pointer. Still to do in P1-1 and P1-2: inline field storage at CoreCLR field
  offsets (objects hold Value slots in a box today), real BaseSize and ComponentSize, the array layout,
  the interface map, AuxiliaryData contents, struct layouts with [StructLayout] offsets. Values on the VM
  stack stay typed Values; the CoreCLR layout is the in-memory form of heap objects and fields.

## Exceptions

All of it is in `exceptions.rs` (runtime) and `translate/eh.rs` (translator); the VM side is the shared
`PushHandler` / `PopHandler` / `exec::unwind` and two small additive hooks in `lumen-vm`
(`FrameInfo::handlers` with `Thread::handler_stack`, and `Lang::throw_event` for the debugger).

- **Regions.** Every distinct `try` range of a method gets a `PushHandler` at its first instruction, naming a stub
  after the body that is one `EH_ENTER` op, and a register that receives the exception. Clauses sharing a range
  (several catches and filters) share the region; nested ranges push outermost first.
- **Two passes on the one-pass unwinder.** The unwinder pops handlers innermost first and lands each on its
  `EH_ENTER`. For an exception that is new the stub first *searches*: from its own region outwards over every
  frame still on the thread it tests catch types and runs filters (a filter is a proto of its own over a copy of
  the owning frame's arguments and locals plus the exception; `ENDFILTER` copies the registers back, so locals a
  filter assigns, as Roslyn does for the exception variable, reach the handler). The catching clause is recorded as
  `(handler stack index, clause)`; none means *unhandled*. The unwind then goes on: a region that is the recorded
  one enters its handler, one with a finally or fault runs it (the I8 continuation
  register preserves the selected handler during nested exceptions) and `endfinally` re-raises, any other
  passes the exception on with a marker so the search is not redone, the stack trace is not extended twice and the
  debugger does not see it again. Filters therefore run before every finally between the throw and the catch, and
  nothing but the search runs for an unhandled exception (CoreCLR runs no finally there either).
- **`leave`.** Pops the handler of each region it exits, innermost first, and runs the finally of each: the finally
  gets a continuation register, `leave` stores the index of the code to resume at (the next step of the same
  `leave`) and jumps to the finally. Identical final destinations share a continuation once
  all enclosing handlers that need to run have been popped. For up to four known destinations
  the compiler emits normal branches after `endfinally`. Other layouts use the continuation
  table (`EhTables::conts`). The I4 index
  distinguishes a normal exit from the I8 handler and clause used for unwinding, even if both
  values are zero. Only an unwinding exception enters a fault clause.
- **Exception objects.** Runtime-raised errors build the CoreLib instance directly (`_message`, `_HResult` from a
  table; no constructor or resource lookup runs), `throw null` raises `NullReferenceException`. The stack trace is
  an `ObjData::Trace` in the `_stackTrace` field: `THROW` resets it, `Lang::throw_at` appends one frame per frame the
  exception passes (method and IL offset), `rethrow` keeps it and adds the "end of stack trace from previous
  location" marker. `System.Exception::GetStackTrace` is replaced by a native (`corelib/natives/exception.rs`, reached through
  `Runtime::il_override`, the one hook that swaps an IL method of CoreLib for a native) that prints CoreCLR's `   at Type.Method(Type name)` lines (frames of `[StackTraceHidden]` methods and types are skipped). `ExceptionNative_GetFrozenStackTrace` copies the trace for `ExceptionDispatchInfo`; `PrepareForForeignExceptionRaise` makes the next `throw` continue the restored trace after the end-of-previous-location marker. Set `LUMEN_CIL_TRACE_ERRORS` to print translation failures and failing type initialisers
  (parameter names from the `Param` table; no file or line, as without a PDB).
- **Unhandled.** `Unhandled exception. ` plus the managed `ToString()` (the same text built natively when managed
  code cannot run yet) on stderr, exit code 134. A `StackOverflowException` (frame limit) is not catchable
  (`Lang::catchable`), runs no finally and prints `Stack overflow.` and the innermost frames.
- **Type initialisers.** An exception out of a `.cctor` becomes the `TypeInitializationException` that every later
  access rethrows (`Runtime::type_init_failure`).
- **Debugger.** `Lang::throw_event`: one `Event::Exception` per throw (a `rethrow` counts as a throw, the internal
  continuation of an unwind does not), `uncaught` when no catch clause of any frame would take it (filters count as
  catching without running).
- **Limits.** A branch from inside a `try` to its own first instruction is rejected (it would push the handler a
  second time); `PushHandler` reaches its stub with a 16-bit offset (methods over 32k code words fail to translate);
  the debugging twins of `lumen_vm::instrument` are not used for CIL yet, and the absolute pcs in `EhTables` would
  have to follow them (`Lang::twin_data`).

## Hooks left for P1

- `.cctor`: `TypeDesc::{cctor, init}`, `Runtime::ensure_class_init` (called by static-field ops and the first call
  into a type).
- Runtime-raised errors: `RtExc` (`NullReference`, `IndexOutOfRange`, `InvalidCast(msg)`, `ArrayTypeMismatch`,
  `Overflow`, `DivideByZero`, `OutOfMemory`, `Other { type_name, message }`) and `Runtime::exc` build the thrown
  `System.*Exception` object; every op that can fail returns `Err(rt.exc(..))` (see Exceptions).
- `resolve_callee` rejects `MethodSpec` and generic parents (P1-4); `kind_of` rejects value types other than
  enums (P1-2).
- Corelib: `corelib::lookup(key)` is the only seam; the generated `icalls_inventory` lists what Mono's CoreLib
  needs. The corelib decision also requires, in the translator: the `Unsafe.*` intrinsics (they act on managed
  pointers, so they land with P1-2's pointer model) and `typeof(T)` / `default(T)` folding with dead-branch
  removal (lands with P1-4's specialisation). Neither is started; P0 only keeps the value model and type system
  compatible (opaque handles, no layout assumptions beyond `string` and arrays).
- JIT: see "JIT" below.

## JIT

The shared `lumen-vm` JIT compiles hot methods (`LUMEN_VM_JIT=0|eager|background` as for every language on the
loop). `src/jit.rs` holds the spec and the extension-op lowering:

- **Values.** `R8` is the number tag and `I8` the integer tag, so `double` and `long` locals live unboxed in machine
  registers (integer `+ - *` deopt on overflow and the interpreter wraps). `I4` is the `Lang::JIT_I32` tag: `int`
  values stay in their slots and native code tests, compares and computes them there (the core `int32` ops,
  and `ExtJit::I32` for the `ARITH` / `CMP` forms of an `int32` pair). References and method values are counted
  inline (`RcSpec` over the `GcBox` strong count); `JIT_EQ` compares references by identity.
- **Calls.** Method values keep their closure behind the object's data pointer, so `JIT_RESOLVE` (`Lang::callee`)
  finds it and calls between translated methods are direct native calls. A method not translated yet resolves to
  nothing and goes through `call_other` as in the interpreter.
- **Extension ops.** `conv.r8` is `ExtJit::ToNum`. Field, element, length and pointer accesses, other conversions,
  checked and `native int` / `float32` arithmetic run a leaf (`ext_fast` and the pointer forms of
  `exec_value_op`: no allocation, no exception) before the full helper, which throws what the leaf declined.
  Allocation, casts, boxing, statics (a `.cctor` may run), virtual lookup, delegates and struct copies are helper
  calls; writes are exact (`LDVIRT` writes the receiver register too, a `MDELEM` store writes nothing). Exception
  ops such as `throw` and catch stubs, async suspension and the debugger's trap leave native code.
  An `endfinally` with direct exits checks the I4 tag inline and takes the exception path on a miss.
  `jit_ext_reads` names the registers of every op whose operands are fixed.
- **Hints.** `int64` / `float64` parameters get parameter guards (`Proto::set_param_guards`), and a method marked
  `[MethodImpl(MethodImplOptions.AggressiveOptimization)]` gets native code at its first entry
  (`Proto::request_native`), as CoreCLR skips tiering for it.
- **Numeric paths.** Typed arithmetic, conversions, bit casts, fields and array elements
  have guarded native paths. The original managed operation handles failed guards. Methods
  that need exception handlers may resume bytecode at a boundary such as `endfinally`.
- **Tests and benchmarks.** `tests/jit.rs` runs programs with `LUMEN_VM_JIT=eager` against the interpreter;
  `cargo bench -p lumen-cil --bench jit --profile fast` times `benches/cs/*.cs` interpreted and compiled.

## Value types and pointers (P1-2)

Details are in the module docs of `valuetypes.rs` and `translate/valuetypes.rs`; the decisions:

- **A struct is its bytes at the CoreCLR field offsets** (`types/layout.rs`), inline in objects, array elements,
  boxes, statics and frames. A managed pointer, a `ref` and an unmanaged pointer are the raw address (`Value::Ptr`),
  so `ldflda`, `ldelema`, `ldloca`, `ldind` / `stind` and `Unsafe`-style code are address arithmetic over the same
  memory that P1-1's `load` / `store` and CoreLib's natives read.
- **Promoted locals and temporaries.** For dense, reference-free numeric structs up to 64 bytes,
  `translate/promote.rs` describes the field layout to the shared VM's `proto/promote.rs` pass.
  The pass replaces private frame slots with one register per field. Proven field accesses and
  copies become scalar operations. Eligible calls inline before promotion, so fields can stay in
  SSA across a constructor, operators, a dot product and a loop. A copy crossing into addressable
  storage materializes the fields at that boundary. Aliasing, escaping addresses, visible debug
  locals, handlers and suspension can require the original frame. `translate/vector.rs` recognizes
  selected CoreLib `Vector2`, `Vector3` and `Vector4` operations after checking identity and layout.
  These include arithmetic, dot products, lengths, distances, normalization, interpolation,
  reflection and the three-dimensional cross product. A small static expression such as
  `Advance(p, v, dt) => p + v * dt` can inline its operators into the caller. The translator
  keeps a real call when a helper requests `NoInlining` or requires class initialization.
  Selected quaternion and matrix operations include position and normal transforms.
  Their lowering checks the CoreLib implementation where evaluation order matters.
  See [C# vector math](../llvm.md#c-vector-math) and [structs across calls](../llvm.md#c-structs-across-calls)
  for standalone and hosted LLVM support.
- **Addressable structs** use a pointer to their bytes (translator kind `Val`). A store copies them
  (`COPY`, counting and releasing the references inside). Calls pass the pointer; a callee that stores to or
  takes the address of a struct argument copies it at entry. A returned struct goes through a return buffer
  (`RETV` / `TAKE`).
- **Frame blocks.** The struct locals, address-taken locals and struct temporaries of a method are one zeroed block
  laid out while translating. It is taken from the chunk stack of the running VM thread when the method starts
  (`FRAME`) and given back when it returns (`FRAME_END`), so vector math on small structs allocates nothing;
  `stackalloc` takes from the same stack. Every block links to the one below it, so a method that catches an
  exception releases the blocks of the frames the exception unwound through (their references included) when a
  handler is entered (`FRAME_END` with `FRAME_TRIM`); natives that swallow a failed managed call do the same with
  `frame_stack_mark` / `frame_stack_restore`; threads and coroutines that end out of order never touch each other's
  stacks, and a stack that empties returns its chunks to a small pool. Async bodies keep their block in an object (`FRAME_HEAP`). A method
  that needs a block it did not plan for is translated again with one.
- **Statics.** A struct static is a box held in its slot; `ref` to a number static turns the slot into a cell that
  `ldsfld` / `stsfld` read through.
- **Delegates** keep CoreLib's real `Wrapper[]` invocation list.
- **Generics.** Value-type instantiations are translated exactly, so the struct locals, fields and temporaries of
  `Span<T>`, `List<T>.Enumerator` and the like use exact layouts. `Unsafe.*`, `RuntimeHelpers.IsReferenceOrContainsReferences`,
  `MemoryMarshal.GetArrayDataReference`, `RuntimeHelpers.CreateSpan` and `Interlocked` are translator intrinsics
  (`translate/intrinsics.rs`) over the raw addresses. `Nullable<T>` boxes to a boxed `T` or null and unboxes back.
  `ValueType.Equals` / `GetHashCode` are natives over the struct bytes. Arrays implement the generic collection
  interfaces through `System.Array+SZArrayHelper`. A reference-typed static passed by `ref` gets a cell that holds
  a counted reference word.
- **Arrays.** Vector and rectangular arrays retain their distinct type identities. The latter support
  explicit lower bounds, up to 32 dimensions and row-major element addressing. A covariant
  reference-array store checks the value. Taking a writable reference checks the exact element
  type because future writes through that reference would bypass the array store.
- **Tail calls.** CIL `jmp` with a matching managed signature replaces the current frame.
  It forwards current arguments, including address-taken arguments. A counted owner below
  the new register window holds by-value copies and the pins of forwarded interior references.
  For fixed arguments and an installed target, native code can replace a frame in a loop and
  enter the new body directly. It shares the VM entry safepoint and frame replacement with
  the interpreter. Calls requiring a hidden owner or a changed base use normal dispatch.
  Tail calls through protected regions, async bodies and vararg transfers are unsupported.
- **Call signatures.** Managed vararg calls preserve the optional tail below the argument window.
  This supports callees using the fixed arguments. Enumerating that tail via `ArgIterator`
  and indirect calls with optional arguments remain unsupported.

## Interior pointers keep their object alive (P1-1)

CoreCLR's GC reports interior pointers, so managed code may hold only `ref arr[i]` or a `Span<T>` over a temporary.
Here a managed pointer stays a raw address (`Value::Ptr`; `Span<T>` and every struct-of-byref stay plain bytes and
copy for free), and unmanaged `void*` / `fixed` pointers are untouched. The base object is kept alive by
**frame-local pinning** (`translate/pins.rs`):

- Where the translator forms an interior pointer (`ldflda`, `ldelema`, `unbox`, multi-dimensional `Address`,
  `MemoryMarshal.GetArrayDataReference`) it first `Move`s the base reference into a *pin register* of the frame
  (the registers between the anchor and the evaluation stack). A register is a counted reference, so the object lives
  until the frame ends. A stable argument can itself serve as the root. Revisited sites accumulate
  distinct owners so earlier pointers remain usable when the slot is reused.
- A method whose signature can hand out a pointer (a `ref` result, a `ref struct` result or `this`, or a `ref struct`
  or `ref` to one among its parameters) copies its pin registers to the runtime's transfer list when it returns
  (`XFER`); every call of such a method adopts the list into a pin register of the caller (`ADOPT`). So `Span<T>`
  returned from `AsSpan()`, `Slice()` or a `ref` getter keeps its array alive in the frame that holds the span,
  through any depth of calls.
- A first translation counts pin sites. Up to 16 registers hold the roots. Overflow sites,
  handlers and loop backedges use a traced set where necessary. A filter shares its parent's
  roots. `TAIL_PINS` merges only the roots when forwarding another jump, allowing old
  argument copies to be reclaimed.
- Unmanaged pointers and pointers retained beyond their stack lifetime require care. This
  mechanism covers neither arbitrary heap storage of byrefs nor pointers across suspension.

Reference words are only ever counted from the GC map of the element type: `Buffer.Memmove<T>` over a type with
references is a translator intrinsic (`COPY` with `ELEMS`), `Array.Copy` is a native over the array's element
type, and `Buffer.BulkMoveWithWriteBarrierInternal`, which sees bytes only, is a plain move.

## Delegates and async (P1-5)

Details are in the module docs of `delegates.rs` and `async_rt.rs`; the decisions:

- **Delegates are CoreLib's own objects.** .NET 11 unified delegates into `Delegate` (`_helperObject`, `_target`,
  `_methodPtr`, `_methodPtrAux`, `_extraData`; the multicast list is a `Wrapper[]` in `_helperObject`), so the runtime
  fills those fields by name and CoreLib code reads them unchanged. `ldftn` pushes a `native int` function pointer
  (`delegates::FnPtr`: method id, registered native, or a marker); `newobj` of a delegate type is the op
  `NEWDELEGATE` (and the runtime-implemented `.ctor` native serves a generic `newobj`); `callvirt D::Invoke` puts the
  delegate in the callee slot and `Lang::call_other` rewrites the window (prepending `_target` for a closed
  delegate) and retries, so Invoke adds no native frame and a coroutine can suspend across it. Multicast runs its
  list in a native loop. Until arrays of structs exist, `CombineImpl`, `RemoveImpl`, `Equals`, `HasSingleTarget`,
  `Target` and `TryGetAt` are replaced by natives over an internal list object (`delegates::replacement`).
  `BeginInvoke` / `EndInvoke` throw `PlatformNotSupportedException`, as on .NET Core.
- **Runtime async on coroutines.** An async method has an *entry* (`method_value`: starts a coroutine over the body
  with `ASYNC_START` and returns the `Task`) and a *body* (the IL, returning the unwrapped value). `call M; call
  AsyncHelpers.Await` (also through `ConfigureAwait`) in an async body calls the body directly: the callee's frames sit
  on the caller's coroutine thread and a suspension parks them all. `AWAIT` is the `AsyncHelpers.Await*` family: a
  completed task is read in place (state flags, `m_result`; no call, no suspension), an incomplete one suspends the
  coroutine (`ExtFlow::Suspend`) after a continuation `Action` was registered on it, and the task's completion resumes
  it (`Resume::Next` with the result, `Resume::Throw` with the exception at the suspension point). By-ref locals are
  cleared after every await of an async body; ref-struct and pinned locals join `Translator::unhoisted`.
  Everything that touches a `Task` is behind `async_rt::Tasks`: `CoreTasks` drives CoreLib's objects, the unit
  tests drive the coroutine, scheduler and await logic with a mock.
- **Threads and timers.** Each `Thread.Start` worker has a resumable VM stack. The interpreter,
  JIT and hosted LLVM can return control to the scheduler at calls and loop polls. Thread
  statics, pending exception searches, return buffers, allocation counters and last-error
  values follow the worker. Sleeping workers and workers waiting for handles or other
  threads park until signalled, timed out or interrupted. The signal operation reserves
  event and semaphore permits for the waiting threads before the caller can reset them.
  A timed `Join` waits for the specified thread. Foreground workers keep the process alive.
  An exception escaping a worker terminates the managed run with the worker's own trace.
  This is cooperative execution on one host thread. A synchronous native callback can delay
  the next turn. A wait without a runnable producer or a wakeup can report deadlock.
- **Awaiting.** `AWAIT` normalizes its operand (Tasks::normalize): a `ValueTask` becomes the `Task` behind it (`AsTask`), a`ConfiguredTaskAwaitable` its task; any other awaiter is driven through `get_IsCompleted`, `UnsafeOnCompleted`/`OnCompleted` and `GetResult` on its own type, which the translator encodes in the op's aux word (`async_rt::Await`).

## Reflection, activation and assembly identity

`Assembly.GetExecutingAssembly` and `GetCallingAssembly` walk the managed caller chain,
including recorded inline frames. `GetEntryAssembly` identifies the entry assembly.
The runtime resolves types, members, array shapes and closed generic arguments using the
assembly and declaring type. Reflection supports ordinary fixed-arity calls, including
virtual dispatch and byref argument updates. Constructor invocation follows the requested
visibility and initialization rules. Reabstracted or ambiguous interface implementations
raise the corresponding managed dispatch error. Reflection wraps the error unless the
caller specifies `DoNotWrapExceptions`.

Custom attributes are read from their declaring assembly. Closed generic arguments
and named properties or fields are resolved before instantiation. `CustomAttributeData`
can inspect the metadata without running the constructor. An `UnsafeAccessor` declaration
generates a forwarding body after checking the attribute identity, target signature
and generic constraints. The normal call and byref rules apply to this body.
Runtime-generated code through `Reflection.Emit`, arbitrary custom binders and the full
set of CLR-synthesized pseudo-attributes remain outside this subset.

Private assemblies loaded through an assembly load context get distinct metadata and
static state. Unloading raises the context event and prevents further loads. Metadata
and statics of already loaded private assemblies stay until runtime teardown. Numeric
formatting uses named culture data on the host unless configured for invariant behavior.
Calendars and collation still use CoreLib's invariant engine.

## P/Invoke and native interop

Module doc: `pinvoke/mod.rs`. Desktop only (Windows, Linux, macOS on x86-64 and AArch64); elsewhere every import of
an application assembly throws `DllNotFoundException` and an unmanaged `calli` throws
`PlatformNotSupportedException`.

- **Which imports bind to native code.** `[DllImport]` methods (and the ones `[LibraryImport]` generates) of
  non-framework assemblies. CoreLib's own imports (`QCall`, `libSystem.Native`, the framework's `kernel32`/`user32`
  calls) keep going to Lumen's natives. The library and entry point are bound on the first call.
- **Probing**, as .NET does it: the importing assembly's directory, then the system search path, with `name.dll` on
  Windows and `libname.so` / `libname.dylib` (and the bare names) elsewhere; `libc` is the C library. On Windows an
  entry point without `ExactSpelling` is also tried with its `CharSet`'s `W`/`A` suffix.
- **Layers.** `lumen_os::dynlib` loads libraries; `lumen_codegen::ffi` builds the call thunks (one per lowered C
  signature: `thunk(target, args, ret)`) and the callback thunks (a C function that forwards its arguments and a
  context word to one dispatcher), and classifies small structs for the host C ABI. `pinvoke/` holds what is CLR:
  marshalling plans (`plan.rs`), native struct layouts and field conversion (`layout.rs`, also used by
  `Marshal.SizeOf` / `StructureToPtr` / `PtrToStructure` / `DestroyStructure` in `corelib/natives/interop.rs`),
  strings (`strings.rs`), the call (`call.rs`) and callbacks (`callback.rs`).
- **Marshalling.** Primitives, pointers and function pointers; blittable structs by value (registers or a copy per
  the C ABI) and by pointer; non-blittable structs (`bool`, ANSI `char`, `ByValTStr`, `ByValArray`, string and
  delegate fields) through a converted copy; `ref`/`out` with `[In]`/`[Out]`; arrays of blittable elements as the
  address of their first element; `string` as UTF-16 or UTF-8 (ANSI is UTF-8, as on .NET for Unix); `bool` as
  `BOOL` (4 bytes) unless `MarshalAs(U1/I1/VariantBool)`; `SafeHandle` arguments and results (results are built with
  the type's parameterless constructor); delegates as function pointers. `[assembly: DisableRuntimeMarshalling]`
  and unmanaged function pointers allow blittable types only.
- **Last error.** Lumen emulates the system error CoreLib reads (`Marshal.GetLastSystemError`); every native call
  sets the real one from it before and copies it back after, and a `SetLastError = true` import stores it for
  `Marshal.GetLastPInvokeError` / `GetLastWin32Error`.
- **Callbacks.** A delegate passed to native code (or `Marshal.GetFunctionPointerForDelegate`) gets one callback
  thunk for the life of the runtime, which also keeps the delegate alive. `&M` of an `[UnmanagedCallersOnly]` method
  is the native address of its thunk, so `delegate* unmanaged` calls and native code reach it the same way. A callback
  runs on the runtime of the native call in progress on its thread; a call from another thread, or with no call in
  progress, returns 0. An exception thrown in a callback is rethrown when the native call returns.
  `Marshal.GetDelegateForFunctionPointer` gives back the original delegate for a pointer of one of its thunks, and
  otherwise a delegate that calls the native function.
- **Unmanaged `calli`.** The translator registers each `calli` with an unmanaged signature (`register_calli`); its
  `FNPTR` op carries the site, and the run time builds and caches a callable per (site, address).
- **Not done:** `StringBuilder`, arrays of non-blittable elements, `LPArray`/`SizeParamIndex`, `PreserveSig = false`,
  structs returned in two registers (SysV/AArch64 9–16 bytes) and SysV structs over 16 bytes by value, `SafeHandle`
  reference counting during a call, freeing strings native code returns, `NativeLibrary`.

## Managed finalizers

The CIL runtime registers classes with a managed finalizer, including derived classes
that inherit one. `GC.Collect()` finds unreachable receivers and queues them on the
cooperative thread. The receiver and its graph stay live through the callback.
`GC.WaitForPendingFinalizers()` drains pending work. `GC.SuppressFinalize` and
`GC.ReRegisterForFinalize` update the registrations. A resurrected object needs a new
registration for its finalizer to run again.

Finalizers run after the collector releases its borrow of the heap. This host has no
dedicated finalizer thread. An embedding application's separate heap poll keeps the
registrations alive until a managed collection. The runtime owns GC handles. Dependent
values follow reachable keys to a fixed point. Short weak handles clear before the
finalization queue becomes a root. Long weak handles also see objects kept alive by
that queue. See `tests/finalizers.rs` and `src/finalizers/handles.rs`.

## Tests

`tests/conformance.rs` builds each `tests/cs/<area>/<name>.cs` with the SDK (`tests/corpus/Prog.csproj`, net11.0;
`// features: runtime-async` programs get the compiler feature), cached by source hash under `<target>/cil-cs/`,
runs the assembly on Lumen and compares stdout with the committed CoreCLR output `<name>.out` (exit code 0).
Only building needs the SDK. `tests/conformance_status.txt` records `pass|fail|skip reason` per program; a
regression fails the test; programs that are skipped or unlisted do not run (`CIL_CONFORMANCE_PROBE=1` runs the
unlisted ones). `CIL_CONFORMANCE_UPDATE=1` rewrites the list (unlisted programs become `skip`),
`CIL_CONFORMANCE_FILTER=x` runs a subset (skipped ones too) and prints output. See `tests/corpus/README.md`.

`tests/promotion.rs` checks the translated instructions and the results in three VM modes.
The [dotnet/runtime drivers](../../crates/lumen-cil/tests/il/RUNTIME.md) run upstream CoreCLR projects
and the original `System.Numerics.Vectors` xUnit assembly. They record per-case comparisons, including
hosted LLVM coverage, independently of the older vendored `tests/il/manifest.txt`.

## Status (P0)

Done: the items above; 15 of 15 P0 programs pass (area p0), the 208 corpus programs are skipped until P1. Console output
uses `\n` (CoreCLR on Windows prints `\r\n`; the harness normalises). An uncaught exception prints
`Unhandled exception. <type>: <message>` to stderr and exits with 134.
