# The runtime in the browser

- **Status:** In progress
- **TL;DR:** Build `lumen-runtime` (engine + Node/Web host APIs) for `wasm32-unknown-unknown` and
  run it in a browser Worker. Crypto and compression come from pure-Rust crates (RustCrypto,
  zlib-rs, brotli, a pure-Rust zstd) so the same code serves native and wasm. Host calls that are
  synchronous in Node but asynchronous in the browser (sync file reads over the network, a
  blocking `execSync` proxied to a server) suspend the guest through a Worker + `Atomics.wait`
  bridge, with JSPI as a leaner path where the browser supports it.

## Today

`lumen-wasm` wraps the engine for wasm32 embedders and, with `--features runtime`, the runtime: it runs
in a Worker on a single-threaded loop that the page drives.

Generators, async functions and modules with a top-level `await` suspend on the shared bytecode loop
and need no threads. The few that the tree-walker runs use OS-thread coroutines
(`crates/lumen-js/src/coroutine.rs`) and throw where they would start: bodies with a direct `eval` in
them, and asynchronous arrows and methods of scripts that contain one.

test262 on the bare engine in Node, without the tests that need modules or `$262`: 50,808 of 50,840 pass, with the
JIT off, on and eager alike. Of the other 32, 24 are such bodies, 7 need `Atomics.wait` to block the only
agent there is and 1 is out of date.

## Shape

```
page ──postMessage──▶ Worker: lumen-wasm (engine + lumen-runtime)
                        │  sync host call
                        ▼
                  SharedArrayBuffer slot ◀── helper Worker awaits the browser Promise
                  Atomics.wait / notify
```

1. **Event loop.** `lumen-runtime` has a single-threaded loop mode: no thread pool, completions
   arrive from the embedder (browser Promises resolved in JS push completions into the loop),
   and the embedder drives turns (`Runtime::run_until_idle`, a "next timer due" query that the
   Worker turns into `setTimeout`). The threaded loop stays the native default.
2. **Module availability on wasm32.**
   - Pure computation, same code as native: path, util, events, assert, buffer, string_decoder,
     url, querystring, punycode, stream, readline (over a provided input), zlib, crypto,
     webcrypto, TextEncoder/Decoder, structuredClone, timers, console, diagnostics_channel,
     async_hooks, vm, Intl.
   - Bridged to browser APIs: `fetch`, `WebSocket`, `crypto.getRandomValues` (the `getrandom`
     crate's `js` feature), `performance`, `console`.
   - A virtual file system (in-memory, optionally backed by OPFS) behind `node:fs`, so sync and
     async fs calls keep their Node semantics.
   - Not available, throwing `ERR_NOT_SUPPORTED_IN_BROWSER`-style errors from the same
     validation path: `net`/`tls`/`dgram`/`http` servers, `child_process`, `cluster`,
     `worker_threads` (until Web Workers back it), N-API/`dlopen`, `bun:ffi`, sqlite (unless a
     wasm SQLite is added later).
   Gating is by `cfg(target_arch = "wasm32")` at the op-registration boundary; the JS builtins
   stay shared and see a missing binding.
3. **Coroutines.** Generators and async bodies must not need OS threads on wasm32. The bytecode
   VM suspends the bodies Lumen IR writes, and natives that await are written as steps
   (`Coroutine::steps`). What is left are the bodies the tree-walker runs: they throw where they
   would start.
   `Atomics.wait` throws a TypeError in a build without shared memory, where no other agent could
   wake the only one there is.
4. **Suspending a sync host call.** A native op marked *suspending* posts its request to a
   helper Worker and blocks on `Atomics.wait` over a `SharedArrayBuffer` until the helper has
   awaited the browser Promise and written the result. The guest observes an ordinary sync
   call; no other job of that realm runs meanwhile, so run-to-completion holds. Requires a
   cross-origin-isolated page (COOP/COEP). Where JSPI (`WebAssembly.Suspending`) is available
   the same op can suspend the wasm stack instead, without a helper Worker or isolation.
   Asyncify is rejected: it instruments the whole interpreter (30–50% size and speed cost).
5. **Crypto and compression.** RustCrypto on every platform for `node:crypto` and
   `crypto.subtle`; WebCrypto is not used underneath (async-only, small algorithm set, no
   incremental hashing). Compression through zlib-rs, `brotli`, and a pure-Rust zstd.
6. **SIMD.** The wasm build enables `simd128` (`.cargo/config.toml`), which turns on the
   vector paths of `lumen-common::scan` (UTF-8/UTF-16/Latin-1 transcoding, ASCII checks, case
   mapping, JSON string scanning, UTF-16 search, typed-array `indexOf`), `memchr` (byte and
   substring search) and `simdutf8` (`lumen_common::utf::from_utf8`). Like .NET's
   NativeAOT-LLVM, this is a build-time choice: a module that contains `v128` instructions does
   not validate on an engine without SIMD (Safari before 16.4, Chrome before 91, Firefox before
   89). For those, build a second module with `LUMEN_WASM_SIMD=0 crates/lumen-wasm/build.sh`
   (every vector path has a scalar fallback compiled in its place) and have the loader pick one
   with `WebAssembly.validate` on a tiny module that uses a `v128` instruction. See
   `docs/jit-notes/simd.md`.

## The JIT on wasm32

The shared `lumen-vm` JIT emits WebAssembly at run time (whole functions and loops of every
language on the shared loop: JS, GDScript, Luau, Python). Each compiled function becomes one small module that imports the
engine's own `env.memory` and `env.table`. A wasm-bindgen embedder enables the `wasm-host`
feature on `lumen-vm` and calls `lumen_vm::wasm_host::install()`. The shared host compiles
each module with a synchronous `new WebAssembly.Module`,
instantiates it, appends its export `f0` to the indirect-function table (linked with
`--growable-table`) and returns that index. A function pointer on wasm32 is a table index, so the
engine calls the code with `call_indirect`, and compiled code calls helpers and other compiled
functions (direct calls) the same way.

The shared JIT is pointer-width generic: frame, thread and stack fields are read with
`PTR_MEM` / `U32_AS_PTR`, handle payloads with `HANDLE_AS_I64` (bytes 12..16 of a handle value are
padding on wasm32), so direct native-to-native calls, inline returns, call-site caches and the
inline table and field paths all run on wasm32. Nothing is gated off. Every shared-loop language
is in the web build (`LuauSession`, `PySession`, `GdSession`). Luau's `Value` stays `repr(u8)` on
32-bit hosts so a vector's `z` keeps bytes 4..8 of the tag word: its handles are 8-byte aligned
there (`GcPayload::HandleAlign = Align8`, `ByteStr` `align(8)`) so they still sit at the payload
offset, and its `bool` byte is at 1 (`VmValue::BOOL_OFFSET`). Python has no `_ssl` in the browser
(`lumen-tls` is a desktop-Unix dependency of `lumen-py`; `lumen-tls` itself uses the bundled
Mozilla roots on wasm32), and `--timeout` is not enforced there (no watchdog thread).

Embedders without a process environment pick modes with `setVmJit("off" | "on" | "leaf-loops" | "traces" | "eager")`
(`JitMode::set_process_default`) and `Session.setJit(bool)` (`Engine::set_jit_mode` for one JS
session), and see the JIT with `jitStats()` and `enableVmJitLog()`
(`lumen_vm::bytecode::jit::set_log_sink`, logging to `console.log`). Use `leaf-loops` to
limit automatic compilation to hot loops in functions without calls or unconditional
interpreter exits. Use `setVmJit("traces")` to compile hot loop regions even when the
surrounding method contains calls. Unsupported branches return to the interpreter.
This mode also compiles frequently called arithmetic functions without loops or calls
after at least 16,384 entries. Tiny getters stay interpreted.
`lumen_vm::wasm_host::stats()` returns the number of loaded modules,
the failure count and the last error. Failed compilations leave the interpreter available.

### Measuring

```
CARGO_TARGET_DIR=... LUMEN_WASM_FEATURES=gdscript crates/lumen-wasm/build.sh node
node crates/lumen-wasm/example/bench-node.mjs [--log] [--traces] [--aot=DIR]
```

`bench-node.mjs` runs fib, a numeric loop and an array loop with the JIT off and on, per engine
(JS and any enabled GDScript, Luau and Python bindings), checks that results agree and
reports the number of wasm modules instantiated. Use `--traces` to compare the interpreter
with hot loop regions. `scripts/wasm-exec-check.js` runs emitted modules differentially
against the IR interpreter (see its header); `LUMEN_VM_JIT_DUMP=<dir>` on native writes each
function's `.wasm` too.

Node 24 on x86-64, `fast` profile, simd128. Milliseconds of a run after the first, median of three
processes; every column prints the same result. `--aot=DIR` adds the last column, the same programs
compiled [ahead of time](llvm.md#webassembly):

| engine | benchmark | JIT off | JIT on | `traces` | AOT |
|---|---|---|---|---|---|
| JS | fib(27) | 79 | 38 (2.1x) | 93 (0.8x) | 3.6 (22x) |
| JS | numeric loop | 813 | 169 (4.8x) | 166 (4.9x) | 166 (4.9x) |
| JS | array loop | 546 | 59 (9.3x) | 49 (11x) | 70 (7.8x) |
| GDScript | fib(27) | 40 | 34 (1.2x) | 42 (1.0x) | 25 (1.6x) |
| GDScript | numeric loop | 315 | 60 (5.3x) | 61 (5.2x) | 60 (5.3x) |
| GDScript | array loop | 171 | 174 (1.0x) | 156 (1.1x) | 45 (3.8x) |
| Luau | fib(27) | 18 | 19 (1.0x) | 38 (0.5x) | 4.1 (4.5x) |
| Luau | numeric loop | 320 | 120 (2.7x) | 117 (2.7x) | 117 (2.7x) |
| Luau | array loop | 280 | 42 (6.6x) | 49 (5.7x) | 31 (9.0x) |
| Python | fib(27) | 50 | 41 (1.2x) | 48 (1.0x) | 8.6 (5.8x) |
| Python | numeric loop | 1372 | 384 (3.6x) | 366 (3.7x) | 141 (9.7x) |
| Python | array loop | 616 | 284 (2.2x) | 515 (1.2x) | 184 (3.4x) |

GDScript and Python compile fib and the array loop twice: the first version expects integers, fails
its guard and is replaced.

### What is left for wasm JIT performance

- **Instantiation cost.** One `WebAssembly.Module` + `Instance` per compiled function, compiled
  synchronously on the engine's thread (about 0.15 ms for a 2–3 KB module in Node). V8 compiles a new module with Liftoff first and tiers it
  up to TurboFan in the background after it gets hot, so short-lived hot code runs Liftoff-quality
  code. Batching several functions per module, or `WebAssembly.compile` off the critical path
  with the interpreter continuing meanwhile (an async install like the native background
  worker), would cut both the per-module overhead and main-thread stalls. On a page's main thread
  Chrome refuses synchronous compiles of modules over 4 KB: run the engine in a Worker.
- **Cross-module calls.** A module imports the runtime's helpers directly, but every call between
  compiled functions is a `call_indirect` through the shared table with a signature check, and V8
  cannot inline across modules. Putting mutually calling functions in one module would let it.
- **Tiering on the web.** wasm32 has its own call and loop thresholds (`exec/tier.rs`). A wrong first
  guess still costs a whole module, so fewer recompiles (`MAX_COMPILES`) or better first types would help.
- **What V8 does with our code.** Our backend emits structured control flow from the IR with
  locals per variable; V8's optimizer redoes register allocation, but memory accesses keep
  bounds checks (on 64-bit hosts V8 uses guard pages, on others explicit checks) and the 64-bit
  NaN-boxed words cost i64 ops on 32-bit hardware. Frame slots live in linear memory, so values
  the IR keeps in variables stay in wasm locals but everything synced to slots is a load/store.

## Verification

- `cargo check-wasm` (alias in `.cargo/config.toml`), or `scripts/wasm-check.sh` for the build
  with and without simd128: builds (not just checks: `arithmetic_overflow` and similar lints only
  fire during codegen) the browser build with every feature that builds on wasm32. Run it after
  changes to `lumen-vm`, `lumen-codegen` or a language crate.
- Smoke test: `crates/lumen-wasm/example/smoke-node.mjs` under Node, or the page
  `crates/lumen-wasm/example/index.html` in a browser. Both run `smoke-script.js` (Buffer, crypto,
  zlib round trips, timers, fetch, a sync fs read through the suspension bridge) and compare the
  outcome with `expected.json`. CI does not run the wasm build.
- The native Node compatibility suite (`scripts/run-node-compat.sh`) stays green.

## Open questions

- OPFS persistence vs. a pure in-memory fs by default.
- Whether `worker_threads` maps onto nested Web Workers.
