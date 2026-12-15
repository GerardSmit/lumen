# The runtime in the browser

- **Status:** In progress
- **TL;DR:** Build `lumen-runtime` (engine + Node/Web host APIs) for `wasm32-unknown-unknown` and
  run it in a browser Worker. Crypto and compression come from pure-Rust crates (RustCrypto,
  zlib-rs, brotli, a pure-Rust zstd) so the same code serves native and wasm. Host calls that are
  synchronous in Node but asynchronous in the browser (sync file reads over the network, a
  blocking `execSync` proxied to a server) suspend the guest through a Worker + `Atomics.wait`
  bridge, with JSPI as a leaner path where the browser supports it.

## Today

`lumen-wasm` wraps the bare engine for wasm32 embedders. Nothing above the engine builds for wasm:
the event loop, timers and I/O completions use OS threads and `mpsc`; generators and async
bodies off the bytecode VM run on OS-thread coroutines (`crates/lumen-js/src/coroutine.rs`), which
fail to start on wasm32.

## Shape

```
page ──postMessage──▶ Worker: lumen-wasm (engine + lumen-runtime)
                        │  sync host call
                        ▼
                  SharedArrayBuffer slot ◀── helper Worker awaits the browser Promise
                  Atomics.wait / notify
```

1. **Event loop.** `lumen-runtime` gets a single-threaded loop mode: no thread pool, completions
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
3. **Coroutines.** Generators and async bodies must not need OS threads on wasm32: the bytecode
   VM already suspends async bodies itself; the remaining thread-based paths (tree-walker
   generators, generators the VM cannot compile) need a wasm path — compile-or-fail to the VM
   on wasm32, with the tree-walker tier unavailable there.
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
node crates/lumen-wasm/example/bench-node.mjs [--log] [--traces]
```

`bench-node.mjs` runs fib, a numeric loop and an array loop with the JIT off and on, per engine
(JS and any enabled GDScript, Luau and Python bindings), checks that results agree and
reports the number of wasm modules instantiated. Use `--traces` to compare the interpreter
with hot loop regions. `scripts/wasm-exec-check.js` runs emitted modules differentially
against the IR interpreter (see its header); `LUMEN_VM_JIT_DUMP=<dir>` on native writes each
function's `.wasm` too.

Node 24, `fast` profile, simd128 (ms, JIT off → on; results identical; 14 modules, none failed),
measured while the JS-specific loop and JIT still existed:

| engine | fib(27) | numeric loop | array loop |
|---|---|---|---|
| JS, deleted JS-specific loop | 119 → 46 (2.6x) | 1884 → 1195 (1.6x) | 1173 → 234 (5.0x) |
| JS, shared loop | 196 → 67 (2.9x) | 4908 → 4848 (1.0x) | 2051 → 3543 (0.6x) |
| GDScript | 104 → 34 (3.1x) | 395 → 496 (0.8x) | 278 → 297 (0.9x) |

The build without simd128 gives the same picture. The shared loop's losses on the loop and array
benchmarks are not wasm-specific: the native CLI showed them too
(2063 → 2910 and 1176 → 1644 ms); GDScript's array loop retires and recompiles its function on
deopts. A JIT module is small (2–3 KB) and costs about 0.15 ms to compile and instantiate.

### What is left for wasm JIT performance

- **Instantiation cost.** One `WebAssembly.Module` + `Instance` per compiled function, compiled
  synchronously on the engine's thread (about 0.15 ms for a 2–3 KB module in Node). V8 compiles a new module with Liftoff first and tiers it
  up to TurboFan in the background after it gets hot, so short-lived hot code runs Liftoff-quality
  code. Batching several functions per module, or `WebAssembly.compile` off the critical path
  with the interpreter continuing meanwhile (an async install like the native background
  worker), would cut both the per-module overhead and main-thread stalls. On a page's main thread
  Chrome refuses synchronous compiles of modules over 4 KB: run the engine in a Worker.
- **Cross-module calls.** Every helper call and every direct call between compiled functions is
  a `call_indirect` through the shared table with a signature check; V8 cannot inline across
  modules. Importing hot helpers as direct imports (`call`) instead of table slots, and putting
  mutually calling functions in one module, would let V8 inline and drop the checks.
- **Tiering on the web.** The thresholds are the native ones. With compile cost far higher than
  on native (a module round-trip through JS), wasm32 likely wants higher call/backedge thresholds
  and fewer recompiles (`MAX_COMPILES`).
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
- `cargo check --target wasm32-unknown-unknown -p lumen-runtime` in CI.
- A headless-browser smoke test (wasm-pack test or a small page) running a script that uses
  Buffer, crypto hashing/ciphers, zlib round trips, timers, fetch, and a sync fs read through
  the suspension bridge.
- The native Node compatibility suite (`scripts/run-node-compat.sh`) stays green.

## Open questions

- OPFS persistence vs. a pure in-memory fs by default.
- Whether `worker_threads` maps onto nested Web Workers.
