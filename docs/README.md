# Lumen documentation

Lumen is one engine hosting JavaScript / TypeScript, Python, Luau, GDScript and Pascal Script on shared
infrastructure.
Start with the [top-level README](../README.md).

## Overview

- [architecture.md](architecture.md): crate map, what is shared and what is per language, how a
  value, string, table and call flow through the core, how a language is added.
- [lumen-ir.md](lumen-ir.md): the program format every language is translated to, its rules, operations and
  passes. Read it before touching a frontend or the lowering.
- [Shared IR optimization](ir-optimizer.md) covers optimization levels, pass statistics and memory contracts.
- [AOT code and data sharing](aot-deduplication.md) covers deduplication, identity guarantees, size measurements and rollout gates.
- [Comparing Lumen with other JavaScript engines](benchmarking.md) runs one small suite on Lumen, QuickJS-ng and Node.
- [Comparing JavaScript execution modes](js-benchmark.md) compares the interpreter and compiled programs with QuickJS-ng.
- [lumen-vm.md](lumen-vm.md): the shared VM core in full (heap, collector, values, strings,
  tables, exec, bytecode, JIT, performance gate).
- [Console garbage collection](console-gc.md) covers small heaps, native LLVM roots,
  allocation limits and the CPU tests for consoles and handhelds.
- [Portable runtime proposal](portable-runtime.md) describes running whole games on all
  consoles through LLVM, the gaps in that path, managed AOT, optional bytecode, hot reload,
  memory budgets and the implementation plan.
- [roadmap.md](roadmap.md): what is next, by language.

## Guides

- [bind.md](bind.md): declaring natives once with `lumen-bind` and what each host derives from a
  declaration (names, arity, errors, classes, operators), plus adding a host.
- [embedding.md](embedding.md): running every language from a Rust application: creating an
  engine, evaluating code, calling functions, passing values, natives, errors, event loop, limits.
- [security.md](security.md): restricting what scripts reach (files, processes, native code,
  SQLite, network, environment), per runtime and on the command line.
- [debugging.md](debugging.md): debugging Luau and Python from VS Code or any DAP client with
  `lumen-cli dap`; what each language supports.
- [cli-features.md](cli-features.md): building `lumen-cli` with fewer languages or host services.
  [The runtime's features](../crates/lumen-runtime/README.md) for embedders.
- [aot.md](aot.md): ahead-of-time compilation: images, native images and what each language supports.
- [llvm.md](llvm.md): compiling whole programs to bitcode, objects and WebAssembly.

## Languages

- [languages/js.md](languages/js.md): JavaScript / TypeScript.
- [languages/python.md](languages/python.md): Python, CPython 3.14 semantics.
- [languages/luau.md](languages/luau.md): Luau, conformance and performance.
- [languages/gdscript.md](languages/gdscript.md): GDScript without the Godot engine.
- [languages/pascal.md](languages/pascal.md): Pascal Script (RemObjects dialect) for event-driven
  host scripting, and how to embed it.
- [languages/rust-feasibility.md](languages/rust-feasibility.md): a study of Rust as a sixth language.

## JavaScript engine internals

The JIT documents below describe the deleted JS-specific JIT (JS now runs on the shared loop and
JIT, [lumen-vm.md](lumen-vm.md)); read them as design background.

- [jit.md](jit.md): design background of the optimizing tier.
- [jit-optimizations.md](jit-optimizations.md): RyuJIT-derived optimization list.
- [jit-notes/](jit-notes/): notes on RyuJIT's LSRA, lowering and emission, optimization passes
  and tiering, written for `lumen-codegen`.
- [typed-tier.md](typed-tier.md): using TypeScript / JSDoc types for faster code (analysis side
  implemented).
- [async-design.md](async-design.md): async functions without promise plumbing.
- [sync-callbacks.md](sync-callbacks.md): sync non-escaping callbacks.
- [performance-roadmap.md](performance-roadmap.md): JS against node (a dated snapshot).

## Runtime and host APIs

- [scheduler.md](scheduler.md): `lumen_os::sched` and the I/O reactor.
- [parallelism.md](parallelism.md): proposed cross-language scheduling, JavaScript threads,
  Web Workers and nonblocking browser interop with JSPI.
- [browser-runtime.md](browser-runtime.md): the runtime in a browser Worker.
- Native pieces in `lumen-host` / `lumen-web`: [native-blob.md](native-blob.md),
  [native-clone.md](native-clone.md), [native-events.md](native-events.md),
  [native-messaging.md](native-messaging.md), [native-network.md](native-network.md),
  [native-urlpattern.md](native-urlpattern.md),
  [native-wasm.md](native-wasm.md), [native-workers.md](native-workers.md).
