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
| `exceptions.rs`, `generics.rs`, `delegates.rs`, `async_rt.rs`, `bind.rs` | documented stubs: the module each P1 area fills |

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

- `int64` and `float64` `+ - *` (and `/` on floats), all signed compares and compare-and-branch use core ops
  (`HAS_INT`: `arith_int` wraps; `Lang::compare_fast` knows every numeric pairing). These are the JIT's `Int` and
  `Num` kinds when the JIT is turned on.
- `int32` `+ - *` are single-word ops (`ADD_I4`, ...). Everything else (`native int`, `float32`, division and
  remainder, unsigned and checked forms, bit ops, shifts, conversions, unsigned and unordered compares) is
  `ARITH` / `CONV` / `CMP` with a sub-op in the aux word, dispatching on the operands' tags. `ext_fast` runs
  them without frame bookkeeping.
- Covered: `ldc.*`, `ldloc` / `stloc` / `ldarg` / `starg`, arithmetic with `.ovf` / `.un`, `conv.*` (all
  `.ovf` forms), comparisons, `br*` / `switch`, `call` to static methods and internal calls, `ret`, `pop`,
  `dup`, `nop`, `ldstr`, `ldnull`, `ldsfld` / `stsfld` with `.cctor` triggering.
- Not yet (clear error naming the opcode): everything in P1 (objects, arrays, value types, byrefs, exceptions,
  generics, delegates). Methods needing more than ~240 registers fail translation (wide frames: `MoveFrom` /
  `MoveTo`). Conditional backward branches are plain compare-and-jumps, so they do not tick the tier counter
  (only `JumpBack` does); the JIT work reshapes loops into the counted form.
- Debugger locals: every argument and local is registered with `Builder::local` (`arg0`, `local0`, ...); the
  line table carries IL offsets.

## Extension-op ranges

| range | owner |
|---|---|
| `128..=159` | P0: typed arithmetic, conversions, comparisons, static fields (`ADD_I4`, `SUB_I4`, `MUL_I4`, `ARITH`, `CONV`, `CMP`, `LDSFLD`, `STSFLD` used) |
| `160..=175` | P1-1 objects |
| `176..=191` | P1-2 value types and pointers |
| `192..=207` | P1-3 exceptions |
| `208..=223` | P1-4 generics |
| `224..=239` | P1-5 delegates and async |
| `240..=247` | P1-6 corelib intrinsics |
| `248..=253` | P1-7 tests |
| `254` | debugger trap; `255` is the VM's `BREAK` |

An area adds its ops inside its range and extends `extops::len` / `extops::name`.

## Decision: CoreCLR's System.Private.CoreLib, managed layout matched exactly

Mono is gone in .NET 12, so the library Lumen loads is the CoreCLR flavour of System.Private.CoreLib, the one
Microsoft's CoreCLR interpreter for wasm / iOS (src/coreclr/interpreter in runtimelab) also runs. That library
reads object and type layout from managed code (RuntimeHelpers.CoreCLR.cs: RawData, RawArrayData,
MethodTable), so the value model matches CoreCLR's managed view:

- An object reference is the address of [MethodTable*][fields...]. heap::Obj is epr(C) with the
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

## Hooks left for P1

- `.cctor`: `TypeDesc::{cctor, init}`, `Runtime::ensure_class_init` (called by static-field ops and the first call
  into a type).
- Runtime-raised errors: `RtExc` and `Runtime::exc` are the one place that builds a thrown value (today a
  string `System.X: message`); P1-3 makes them real exception objects and adds catch regions (the translator
  rejects bodies with EH clauses today).
- `resolve_callee` rejects `MethodSpec` and generic parents (P1-4); `kind_of` rejects value types other than
  enums (P1-2).
- Corelib: `corelib::lookup(key)` is the only seam; the generated `icalls_inventory` lists what Mono's CoreLib
  needs. The corelib decision also requires, in the translator: the `Unsafe.*` intrinsics (they act on managed
  pointers, so they land with P1-2's pointer model) and `typeof(T)` / `default(T)` folding with dead-branch
  removal (lands with P1-4's specialisation). Neither is started; P0 only keeps the value model and type system
  compatible (opaque handles, no layout assumptions beyond `string` and arrays).
- JIT: `Lang::JIT` is `None`. The tags are laid out for it (`R8` number, `I8` integer); the work is `JitSpec`,
  `jit_ext` lowering for the `int32` ops and the loop shape above (P2).

## Tests

`tests/conformance.rs` builds each `tests/cs/<area>/<name>.cs` with the SDK (`tests/corpus/Prog.csproj`, net11.0;
`// features: runtime-async` programs get the compiler feature), cached by source hash under `<target>/cil-cs/`,
runs the assembly on Lumen and compares stdout with the committed CoreCLR output `<name>.out` (exit code 0).
Only building needs the SDK. `tests/conformance_status.txt` records `pass|fail|skip reason` per program; a
regression fails the test; programs that are skipped or unlisted do not run (`CIL_CONFORMANCE_PROBE=1` runs the
unlisted ones). `CIL_CONFORMANCE_UPDATE=1` rewrites the list (unlisted programs become `skip`),
`CIL_CONFORMANCE_FILTER=x` runs a subset (skipped ones too) and prints output. Corpus: 208 programs in 19 areas
plus the 15 P0 programs in `p0/`; see `tests/corpus/README.md`. `tests/il/` (vendored bring-up tests and the
`IL_Conformance` manifest) is not wired into the harness yet. Unit tests: `corelib::format`.

## Status (P0)

Done: the items above; 15 of 15 P0 programs pass (area p0), the 208 corpus programs are skipped until P1. Console output
uses `\n` (CoreCLR on Windows prints `\r\n`; the harness normalises). An uncaught exception prints
`Unhandled exception. <type>: <message>` to stderr and exits with 134.
