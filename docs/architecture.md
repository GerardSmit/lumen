# Architecture

Lumen is one engine hosting several languages: JavaScript / TypeScript (`crates/lumen-js`), Python
(`crates/lumen-py`), Luau (`crates/lumen-luau`), GDScript (`crates/lumen-gdscript`) and Pascal
Script (`crates/lumen-pascal`). This page explains the crate map, what is
shared and what is per language, how a value, a string, a table and a call move through the
shared core, and how a new language is added. The shared core itself is specified in
[lumen-vm.md](lumen-vm.md); this page does not repeat it.

## Rules the layering follows

- **Reuse before writing.** Before implementing anything, check what Lumen already has. If the
  existing code is tied to one language (JS `Value`s, a JS string type), split it: the
  language-neutral core moves into a shared crate and each language keeps a thin adapter. Code is
  never copied between engines.
- **Languages extend the base, never fork it.** The heap, collector, string core, containers,
  frames, coroutines, bytecode loop and JIT front end exist once. A language adds its own value
  enum, extension opcodes, slow paths and standard library through traits and constants the
  base defines (`GcPayload`, `CollectHost`, `Lang`, `JitSpec`, `TableSpec`). If the base is
  missing something a language needs, the base gains a generic hook; the language does not carry
  a private variant of the base.
- **Well-specified formats use maintained crates.** Codecs, compression, cryptographic
  primitives and certificate parsers are wrapped in the shared crates, not rewritten per language.
- **Nothing gets slower.** A language moves onto a shared piece only when its benchmarks are on
  par with its previous implementation (the performance gate, see
  [lumen-vm.md](lumen-vm.md)).

## Crate map

| Layer | Crates | Contains |
|---|---|---|
| Languages | `lumen-js` (JS/TS), `lumen-py`, `lumen-luau`, `lumen-gdscript`, `lumen-pascal` | Lexer, parser, compiler, value enum, language semantics, standard library, CLI |
| Shared VM core | `lumen-vm` | Heap and cycle collector, value layout contract and NaN-box packing, string core, ordered map / dense array / shapes, frames, handlers, coroutines, tiering, inline-cache pages, register bytecode, dispatch loop, JIT front end |
| Code generation | `lumen-codegen` | Typed low-level IR (codegen IR), its passes, and Lumen's own x86-64 / AArch64 / ARM / wasm machine code emitters. `lumen-vm::exec::native` turns its output into runnable code |
| LLVM code generation | `lumen-llvm` | Turns codegen IR into LLVM IR, and that into native code |
| Native bindings | `lumen-bind` (+ `macros`) | `#[op]`, `#[class]`, `#[module]` declarations, the `Host` trait each language implements, `Index` and the other neutral argument types |
| Neutral algorithms | `lumen-common` | Bigint, Unicode, byte codecs, civil dates and time zones, hashing, compression, the cycle-collection schedule. No OS calls, so it can become `no_std + alloc` |
| OS services | `lumen-os` | File-system primitives and the `vfs` backends, sockets, processes, signals, scheduler, reactor, executable memory, errno |
| Crypto / TLS | `lumen-crypto`, `lumen-tls` | Asymmetric crypto behind one backend trait; TLS transport |
| JS runtime | `lumen-host`, `lumen-timers`, `lumen-web`, `lumen-webstreams`, `lumen-node`, `lumen-runtime`, `lumen-repl`, `lumen-cli`, `lumen-aot`, `lumen-wasm`, `lumen-html*` | Event loop, Web and Node APIs, packaging, the browser build |
| Test harnesses | `test262-runner`, `node-compat-runner`, `cpython-test-runner`, `lumen-difftest` | See the per-language pages |

Dependencies run downward: languages depend on the shared core, `lumen-bind`, `lumen-common` and
`lumen-os`; `lumen-vm` may depend on `lumen-common`, never the reverse; nothing in the shared
layers depends on a language. (`lumen-py` has `lumen-js` as a dev-dependency only, for
`tests/dual_lang.rs`.)

## What is shared and what is per language

| Concern | Shared | Per language |
|---|---|---|
| Objects | `Gc<T>` boxes, slab heap, refcount header, weak handles, deferred drop | The payload type `T` and its `GcPayload` impl (edges to trace, clear, weak sweep) |
| Collection | Cycle collector driver, generational schedule, finalizer / resurrection protocol | `CollectHost`: side tables, extra roots, finalizer meaning (`__del__`, WeakRef callbacks) |
| Values | 16-byte layout contract, `PackSpec` / `Packed` NaN boxing | The `Value` enum and tag table (JS `Undefined` / `Sym`, Python `NotImplemented`, Luau `Vector`) |
| Strings | `StrCore`: refcounted byte buffer, in-place append, ropes, views, cached hash | Encoding layer: JS UTF-8 plus UTF-16 index, Python code-point index, Luau raw bytes |
| Containers | `OrderedMap`, `DenseStorage`, `ShapeTable` | Which one an object uses, and what a key lookup means |
| Execution | Frames, handlers and unwind, coroutines, tier counters, IC pages, the dispatch loop | The compiler to bytecode, extension ops, slow paths (coercions, metamethods, dunder protocol) |
| Native code | JIT front end for core ops, `exec::native` backends | `JitSpec` / `TableSpec` describing the value and table layout; lowering of extension ops |
| Natives | `lumen-bind` descriptors, argument conversion, errors | One `Host` impl per language |
| Standard library | Algorithms in `lumen-common`, OS access in `lumen-os` | The library surface and its error wording |

Why: the performance-critical pieces (refcount protocol, collector, string append, array
storage, frame handling, tiering, inline caches) are the same problem in every language. Fixing
or speeding one of them in a shared crate benefits every language, and a language-specific copy
would drift. The pieces that define a language (what `+` means, what a property lookup does,
how errors are worded) cannot be shared, so the base exposes them as hooks.

Every language runs its compiled code on the shared loop and JIT and writes that code through
[Lumen IR](lumen-ir.md). Luau, GDScript and Pascal are built on the shared core throughout.
Python runs on the shared heap, collector, loop and JIT. JS uses the shared
heap, collector, strings and containers; functions that IR does not write stay on the
tree-walker (see [languages/js.md](languages/js.md) and [roadmap.md](roadmap.md)).

## How things flow through the shared core

### A value

Every language's `Value` follows one layout contract: 16 bytes, tag byte at offset 0, payload at
offset 8, handles one pointer wide. Numbers, booleans and nil are payloads; strings and objects
are one-word refcounted handles (`StrCore`, `Gc<T>`). The shared loop and the JIT only need to
know which tags are plain bit copies (`Lang::trivial`) and which hold a counted handle
(`RcSpec`), so they copy and release values without calling into the language.

Where a value is stored in an array, it may be packed into an 8-byte NaN-boxed word
(`PackSpec`, 48-bit payload, canonical NaN). Each language supplies the tag table; the packing,
the layout checks and the native-code readers are shared.

### A string

`StrCore` is a one-pointer header (`strong`, `len`, `cap` plus flags) followed by bytes. Appending
to a uniquely held string happens in place; concatenation can build a cons rope that flattens
lazily; large roots can be viewed without copying and compacted later; the hash is cached. The
core makes no encoding assumption: the language's encoding layer decides what a character is
(JS adds a UTF-16 index over UTF-8 storage, Python a code-point index, Luau uses raw bytes). A
string constant in bytecode is a language `Value`, so `Lang::concat` and the JIT's inline
reference counting treat strings like any other counted handle.

### A table

A language object is a `Gc<T>` whose payload picks shared containers: Luau tables hold a packed
array part (NaN-boxed words) and a node vector; JS objects use `Shapes` (hidden classes) plus
slots and dense element storage; Python dicts use `OrderedMap` with caller-supplied hashing and
an equality callback that can re-enter the interpreter for `__eq__`. Bytecode reaches tables
through the core ops `GetIndex`, `SetIndex`, `GetField`, `SetField`, `Method`: the loop calls the
language's fast hook (borrowed operands, no re-entry, inline caches), and on a miss its slow hook
(metamethods, growth, errors). A language that describes its tables with `TableSpec` also gets
these ops inlined in native code, with guards that fall back to the same helpers.

### A function call

`Call` reads the callee through `Lang::callee`: a bytecode closure, a native, or something else.

- **Bytecode closure.** The loop pushes a frame on the thread's register stack (the callee's
  registers start right after its arguments, so nothing is copied) and continues in the same
  native frame, without recursion.
- **Native.** `Lang::call_native` receives the arguments through the thread and returns a result
  count, or yields. Natives declared with `lumen-bind` are wrapped by the language's `Host`, which
  converts arguments and errors.
- **Other** (`__call`, `__call__`). `Lang::call_other` either produces results or rewrites the
  call window and retries.
- **JIT.** A hot prototype compiles to native code; a call with a known argument count to
  another compiled closure is a direct native call. Any guard that fails exits with the exact pc,
  and the interpreter continues from there.

Errors are thrown through `exec::unwind` to the nearest handler (`PushHandler` / `PopHandler`);
coroutines park their whole frame stack on the heap (`exec::Coroutine`), which is also what
generators and `async` need.

## Adding a language: the Luau worked example

Luau (`crates/lumen-luau`) was the first language built on the shared loop from the start.
The steps, with the Luau files:
(The native-binding side of a new host is in [bind.md](bind.md#adding-a-host-for-a-new-language).)

1. **Front end.** A lexer and parser producing an AST with name resolution
   (`lexer.rs`, `parser.rs`, `ast.rs`). Luau's type annotations are parsed and skipped.
   Language features that change parsing (attributes, `const`, `class`, if-local) are covered by
   parsing every upstream conformance script in a test.
2. **Lumen IR to the shared ISA.** `ir/` writes the syntax tree as Lumen IR and `lumen_vm::ir::encode`
   produces the `lumen_vm::bytecode` prototypes; `compile.rs` keeps the options, parameter types
   and class shapes it hands to the `CompileTarget: Lang` trait. The bytecode uses the core ops
   and the language's extension ops from `extops.rs` (`EXT_BASE`..255:
   `NEW_TABLE`, `SET_LIST`, `TO_STRING`, class ops, imports, coverage, private members).
   Table-size prediction (`shape.rs`) mirrors upstream's so `next` order matches.
3. **Values and objects.** `value.rs` defines the `Value` enum under the layout contract and the
   `LuauPack` tag table; `obj.rs` the heap payload (`Obj` with `GcPayload`); `table.rs` the
   table on shared containers; strings use `StrCore` as raw bytes.
4. **`impl Lang for Runtime`** (`lang.rs`, `ops.rs`, `runtime.rs`). Fast hooks for numbers,
   tables, strings and inline caches; slow hooks for metamethods and coercions; `ext` for the
   extension ops; error positions and tracebacks as upstream reports them. `pcall` / `xpcall`
   are built-in bytecode so coroutines can yield across them. The collector side
   (`CollectHost`, weak tables, finalizers) lives with the runtime.
5. **Native tier.** `Lang::JIT` returns a `JitSpec` (tags, truthiness, IEEE ops, inline
   refcounts, cell reads, direct calls) and `Lang::JIT_TABLE` a `TableSpec` (array part, length,
   constant-key field caches). `jit_ext` says which extension ops are helper calls. `tests/jit.rs`
   runs scripts with every function compiled at first entry to meet guards compiled for another
   shape.
6. **Natives through `lumen-bind`.** `bind.rs` is the Luau `Host`: it maps every declaration to
   native functions with `luaL_argerror`'s wording, and positions use `lumen_bind::Index`, which
   the host converts to 1-based. The whole standard library (`stdlib/`) is declared this way.
7. **Conformance harness.** `src/main.rs` (`lumen-luau --conformance`) provides the host
   functions upstream's runner gives each script, `tests/conformance.rs` runs the vendored
   scripts one process each, and `tests/conformance_status.txt` records the expected status of
   every script. The harness fails on a regression and reports newly passing scripts.

Everything language-neutral that was needed along the way went into `lumen-vm`: for example
`TableSpec`, `ExtJit::Int32`, direct JIT calls, and the safepoint hooks were added generically,
not in `lumen-luau`.

Python took the same steps one at a time: first the heap and collector (`PyCollect` host on
`lumen_vm::collect`, generations in `collect::generations`) and `OrderedMap` for dicts, then
Lumen IR, the shared loop and the JIT.

## Where to go next

- [bind.md](bind.md): the `lumen-bind` declaration model and the `Host` trait, and
  [embedding.md](embedding.md): running the engines from Rust.
- [lumen-vm.md](lumen-vm.md): every shared module and its contract.
- [languages/js.md](languages/js.md), [languages/python.md](languages/python.md),
  [languages/luau.md](languages/luau.md), [languages/gdscript.md](languages/gdscript.md),
  [languages/pascal.md](languages/pascal.md).
- [roadmap.md](roadmap.md).
