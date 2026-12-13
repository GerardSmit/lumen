# C# (CIL) on Lumen: plan

Goal: run .NET IL (C# compiled by Roslyn) on Lumen's shared VM, so Ember (`D:\Sources\ember`, a Rust 2D
engine with C# gameplay scripts) can iterate without NativeAOT/LLVM builds, hot reload on every platform
(web and iOS included), and share one runtime, JIT, GC, debugger and `lumen-bind` API with Luau, GDScript,
JS and Python. Release builds keep NativeAOT; Lumen is the iteration path and a candidate web runtime.

Source language is IL, not C#: Roslyn stays the compiler (kept warm in-process, ~100 ms per edit). A C#
front end in Rust is out of scope.

## Shape

New crate `crates/lumen-cil`, built like `crates/lumen-luau` / `crates/lumen-gdscript`:

| Module | What |
|---|---|
| `metadata/` | ECMA-335 PE/metadata/IL reading through a maintained crate (wrapped), plus our own resolution layer (assemblies, type refs, member refs, signatures, generic instantiations). |
| `types/` | Runtime type system: `TypeDesc` (class, struct, enum, interface, array, pointer, byref, generic param, instantiated), field layout, vtables and interface maps, statics and `.cctor` running, casting rules. |
| `value.rs`, `heap.rs` | `impl Lang` value model on the shared heap: tagged scalars (i32, i64, f32, f64, native int, object ref, managed pointer), objects with a type handle and inline fields, boxed values, SZ and MD arrays, strings on `lumen_vm::string`. |
| `translate/` | IL (stack machine) to shared register bytecode: stack-to-register mapping, typed core ops, CIL extension ops (`newobj`, `castclass`, `isinst`, `box`, `ldflda`, `ldelema`, `initobj`, `ldtoken`, `ldftn`, `calli`, ...). Types are exact, so the JIT gets kinds without speculation. |
| `exceptions.rs` | try/catch/filter/finally/fault regions on shared unwind; `leave`, `endfinally`, `rethrow`, stack traces. |
| `generics.rs` | Instantiation: shared code for reference types with a runtime generic dictionary, specialised code for value types (as CoreCLR does). |
| `delegates.rs` | Delegates, multicast, `ldftn`/`ldvirtftn`, function pointers. |
| `async_rt.rs` | Runtime async (`MethodImplOptions.Async`, `AsyncHelpers.Await*`) on `lumen_vm` coroutines; classic Roslyn state machines are plain IL. |
| `corelib/` | Base class library: load real `System.Private.CoreLib` IL where possible, internal calls (`[MethodImpl(InternalCall)]`, FCalls, intrinsics) written in Rust on `lumen-common`, with `lumen-bind`. |
| `bind.rs` | `lumen-bind` host for C#: .NET names, overloads, value types, exceptions. |
| `cli.rs` | `lumen-cli app.dll` / `--lang cs`; `lumen-cli run file.cs` compiles through a warm Roslyn (dotnet SDK installed) to IL in memory. |

## Phases

**P0, foundation (one agent, lands first).** Crate, metadata wrapper, type system core, value model,
translator for arithmetic, locals, args, branches, static calls, `ret`; run a static `Main` that prints ints
through a temporary `Console.WriteLine` internal call. Fixes module boundaries and the extension-op table
layout that P1 agents extend. Conformance harness skeleton.

**P1, in parallel on the foundation (one agent each):**
1. Objects: classes, fields, virtual and interface dispatch, `newobj`, casting, statics and `.cctor`,
   strings, SZ/MD arrays, boxing, `ldtoken`, enums.
2. Value types and pointers: struct locals and fields, `ldloca`/`ldflda`/`ldelema`, `ldind`/`stind`,
   `initobj`/`cpobj`/`sizeof`, `Span<T>`, ref returns and ref structs, unmanaged pointers, `calli`.
3. Exceptions: all region kinds, filters, two-pass semantics, `leave` through finallies, stack traces,
   exceptions thrown by the runtime (`NullReferenceException`, `IndexOutOfRangeException`, overflow,
   `InvalidCastException`, `DivideByZeroException`).
4. Generics: shared and specialised instantiation, constraints, generic virtual methods, static abstract
   interface members.
5. Delegates and async: delegates, events, lambdas and closures (Roslyn display classes), runtime async on
   coroutines (sync fast path native, suspension parks frames, byref/ref-struct locals cleared per spec),
   classic async, `Task`/`ValueTask` from corelib.
6. Corelib: strategy for loading `System.Private.CoreLib` IL (from the installed shared framework or a
   build), inventory and implementation of internal calls, game-relevant first: collections, LINQ,
   strings and formatting, `Math`/`MathF`, `Span`, `Console`, `Environment`, threading primitives used by
   `Task`.
7. Tests: differential corpus. C# programs under `crates/lumen-cil/tests/cs/` compiled with the installed
   SDK, expected output from CoreCLR, compared with Lumen. Plus a runner for runtimelab
   `src/tests/JIT/IL_Conformance` and `CodeGenBringUpTests` where they fit.

Why: on desktop, Ember's hosted CoreCLR plus a warm Roslyn already iterates fast. Lumen-IL is for the web and
phones: showing a game to friends from a link, or editing and running on a phone, where there is no CoreCLR JIT
and no hot reload today. The end state is Roslyn itself (IL) running on Lumen in the browser, so C# compiles and
runs on the device with no .NET install.

**P2:** Ember integration (`Ember.Scripting` `HostApi` calls through `lumen-bind`, `examples/bounce` on
Lumen desktop then web), hot reload by method-body replacement, JIT performance on typed IL, DAP adapter,
AOT through the generic shared-bytecode AOT.

**P3:** Roslyn on Lumen-IL in the browser and on phones: compile C# on the device, then hot-load the IL.

## Rules for every agent

- Generic first: anything language-neutral goes to `lumen-vm` / `lumen-common` / `lumen-bind`, additive.
- Vendored test sources stay unmodified.
- Targeted tests only; the coordinator runs full suites.
- Reuse maintained crates for well-specified formats (ECMA-335 metadata, PE).

## P0 status

P0 landed: crate, metadata over cildec, type system core, value model, translator, runtime, CLI, conformance harness (15/15). Design, module layout, extension-op ranges and hooks: [csharp.md](csharp.md).

