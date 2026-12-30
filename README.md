# lumen

Lumen is one engine that hosts several languages on shared infrastructure, plus a runtime
(event loop, Node and Web APIs) built on top of the JavaScript host.

- **JavaScript / TypeScript** (`crates/lumen-js`): a from-scratch engine, test262-complete.
- **Python** (`crates/lumen-py`): a from-scratch implementation targeting CPython 3.14 semantics.
- **Luau** (`crates/lumen-luau`): checked against upstream Luau's own conformance scripts.
- **GDScript** (`crates/lumen-gdscript`): Godot 4's language without the Godot engine, checked
  against Godot's test scripts.
- **Pascal Script** (`crates/lumen-pascal`): the RemObjects dialect, for scripts that react to the
  events of a host application.

All of them keep only their language semantics (parser, value model, standard library). The heap,
cycle collector, strings, containers, frames, coroutines, the bytecode loop and the JIT live once in
the shared core `crates/lumen-vm`. Every frontend ends at [Lumen IR](docs/lumen-ir.md), from which
both the bytecode and ahead-of-time compiled programs are made. Algorithms that do not depend on a
language live in `crates/lumen-common`, OS access in `crates/lumen-os`, and native functions are
declared once for every language with `crates/lumen-bind`. See
[docs/architecture.md](docs/architecture.md).

The runtime does not use `tokio`, `mio`, `rustyline` or `serde`. `unsafe` is concentrated in the
object heap (`lumen-vm`), the inline-cache and JIT fast paths, the OS layer and the N-API addon
loader.

## Languages and status

| Language | Semantics target | Checked against | Page |
|---|---|---|---|
| JavaScript / TypeScript | ECMAScript (latest); TypeScript syntax is parsed and stripped | test262: 53,574/53,574, on the bytecode tier and `LUMEN_TIER=interp` | [js.md](docs/languages/js.md) |
| Python | CPython 3.14 | a corpus of 379 scripts compared with CPython's output; CPython's own `Lib/test` | [python.md](docs/languages/python.md) |
| Luau | Luau release 750 | 57 of 58 upstream conformance scripts pass | [luau.md](docs/languages/luau.md) |
| GDScript | Godot 4.x | Godot's GDScript test scripts: 332 pass, 124 fail, 54 need the engine and are skipped | [gdscript.md](docs/languages/gdscript.md) |
| Pascal Script | RemObjects Pascal Script | scripts with recorded output | [pascal.md](docs/languages/pascal.md) |

All five run on the shared register bytecode loop and JIT, and `lumen-cli` runs all of them.

- **JavaScript.** One test262 test is skipped: `annexB/.../block-decl-func-skip-arguments.js`
  predates the current FunctionDeclarationInstantiation text and contradicts two SpiderMonkey staging
  tests (and V8). A tree-walking interpreter is the reference for the bytecode tier and runs the few
  functions that Lumen IR does not write.
- **Python.** CPython 3.14.8's standard library is vendored unmodified; the interpreter, builtin
  types and the C-implemented modules are Rust. One corpus script fails on every platform (it was
  written for 3.12 opcodes). On Windows 21 more fail, most of them because `_socket`, `_ssl` or a
  POSIX call is missing there.
- **Luau.** The script that fails is `types`, which compares the globals against the type checker's
  builtin definitions; Lumen has no type checker.

## Architecture at a glance

```
  JavaScript    Python    Luau    GDScript    Pascal Script
  lexer, parser, scopes, types: one front end per language
        \          |        |        |          /
         v         v        v        v         v
  +--------------------------------------------------------------------+
  | lumen-vm                                                           |
  |  ir:       Lumen IR, its checks and passes                         |
  |            -> bytecode, or -> LLVM IR (lumen-llvm) for AOT         |
  |  bytecode: register ISA, dispatch loop (generic over `Lang`),      |
  |            JIT front end (JitSpec / TableSpec) -> lumen-codegen    |
  |  exec:     frames, handlers, coroutines, tiering, inline caches    |
  |  managed:  the runtime that ahead-of-time compiled programs call   |
  |  table:    ordered map, dense array, shapes                        |
  |  string:   refcounted byte core, ropes, views                      |
  |  value:    layout contract, NaN-box packing                        |
  |  heap + collect: Gc<T> slab heap, cycle collector, generations     |
  +--------------------------------------------------------------------+
        |                                          |
        v                                          v
  lumen-common (language-neutral algorithms,   lumen-os (files, vfs, sockets,
  no OS calls: bigint, Unicode, codecs,        processes, scheduler, reactor,
  dates, time zones, hashing, compression)     access policy, executable memory)

  lumen-bind: native functions declared once, exposed by a Host per language
  lumen-host / lumen-runtime / lumen-node / lumen-web: the JS runtime on top
```

Details: [docs/architecture.md](docs/architecture.md) and, for every shared module,
[docs/lumen-vm.md](docs/lumen-vm.md).

## Install

Grab a nightly prebuilt runtime on macOS arm64/x86_64 or Linux x86_64/arm64 (tagged releases
also publish Windows x86_64 binaries):

```sh
curl -fsSL https://raw.githubusercontent.com/GerardSmit/lumen/main/scripts/install.sh | bash
```

It installs the `lumen` CLI to `~/.lumen/bin` from the rolling `nightly` release
(`LUMEN_INSTALL` and `LUMEN_RELEASE` override the location and tag). Other platforms build from
source, see below.

## Build and run

### One CLI for every language

The default `lumen-cli` runs JavaScript/TypeScript, Python, Luau, GDScript
and Pascal Script. The script extension or shebang selects the
language. Override it with `--lang js|py|luau|gd|pascal`. The first enabled
frontend in that order is the default.

```sh
cargo build --release -p lumen-cli
./target/release/lumen-cli file.js [args]          # run a script (JS: to loop quiescence)
./target/release/lumen-cli script.py [args]        # Python: sys.argv
./target/release/lumen-cli script.luau [args]      # Luau: `...` and `arg`
./target/release/lumen-cli -e 'code'               # evaluate a string (JS)
./target/release/lumen-cli --lang py -c 'print(1)' # -e or -c for Python
./target/release/lumen-cli --lang luau - < x.luau  # run standard input
./target/release/lumen-cli script.gd               # GDScript: runs main()
./target/release/lumen-cli script.pas [Proc args]  # Pascal Script: the main block, then Proc
./target/release/lumen-cli                         # JS REPL (or: lumen-cli repl)
./target/release/lumen-cli --lang py               # Python REPL; --lang luau for Luau
./target/release/lumen-cli --version               # version and the languages built in
```

Exit codes and uncaught-error output follow each language (`Uncaught ...` for JS, a traceback
for Python, the message and `stacktrace:` for Luau). Language-specific flags work when that
language is selected (`-m module` for Python, `--disasm` for Luau). `--timeout=MS` stops a script of
any language. `compile` packs a JavaScript, Luau, GDScript or Python program into an image, and with
`--backend llvm` compiles a program of any language to LLVM bitcode or an object file: see
[docs/aot.md](docs/aot.md) and [docs/llvm.md](docs/llvm.md). `lumen-cli dap` debugs Luau and Python scripts from an editor
([docs/debugging.md](docs/debugging.md)).

By default a script reaches everything your user account does. `--permission` limits it to the files,
network, processes and native code you list, in every language:

```sh
./target/release/lumen-cli --permission --allow-fs-read=/srv/data script.py
```

See [docs/security.md](docs/security.md) for the options, and for the same limits when embedding.
[docs/cli-features.md](docs/cli-features.md) covers builds with fewer languages or host services.

### JavaScript

For memory-sanitizer diagnostics, building `lumen-cli` with `--features system-allocator`
uses Rust's system allocator instead of the size-class cache. This lets AddressSanitizer
observe individual frees and detect use-after-free inside Rust/host code; generated JIT
instructions are not sanitizer-instrumented. The feature is off by default and does not
change the normal runtime's allocator. With a nightly toolchain, an example build is:

```sh
RUSTFLAGS='-Zsanitizer=address -Cforce-frame-pointers=yes -Cdebuginfo=1' cargo +nightly build --profile fast --target aarch64-apple-darwin -p lumen-cli --features system-allocator
```

The size-class allocator's `mem-stats` allocation counters are unavailable in this mode.

With the normal allocator, `--features mem-stats` plus `LUMEN_MEM_STATS=1` prints a memory breakdown at
normal exit; [docs/languages/js.md](docs/languages/js.md#memory) describes it.

The engine also ships a minimal standalone shell (the test262 host, no runtime/host APIs):

```sh
cargo build --release -p lumen-js --bin lumen
./target/release/lumen file.js [more.js ...]
```

Tier selection (JS): `--tier=interp|bytecode` (**bytecode is the default**; `jit` is accepted as
an alias for it) or `LUMEN_TIER=interp` to force the reference tree-walker. Functions tier up
after a call-count threshold, immediately if the body contains a loop. Compiled JS runs on the
shared register loop of `lumen-vm` with its JIT, like the other languages (see
[docs/lumen-vm.md](docs/lumen-vm.md)). JIT switches: `LUMEN_VM_JIT=off|on|eager`,
`LUMEN_NO_JIT`; `LUMEN_TIER_LOG=1` reports compile bails and `LUMEN_IR_LOG=declined` why Lumen IR declined a
function, which then stays on the tree-walker.

Feature flags of the engine crate: `compiler` (parse and run source), `jit`, `typed` and `intl` (about
3 MB of the release binary) are on by default. `embed` adds the embedder API and `parallel` the
parallel worker driver.

### Python

```sh
cargo build --release -p lumen-cli         # or -p lumen-py for the standalone `lumen-py`
./target/release/lumen-cli script.py [args]
./target/release/lumen-cli --lang py -c 'print(1 + 1)'
./target/release/lumen-cli --lang py -m module [args]
```

Options: `--timeout=MS`, `--max-memory=MB`, `-X int_max_str_digits=N`. The CPython standard
library is embedded (Brotli-compressed, comments stripped); feature `py-stdlib-external` reads it
from a directory (`LUMEN_PY_STDLIB`) instead, `py-stdlib-full` embeds every vendored module and
`py-stdlib-comments` keeps comments.

### Luau

```sh
cargo build --release -p lumen-cli                   # or -p lumen-luau for `lumen-luau`
./target/release/lumen-cli script.luau [args]       # script's `...` are the arguments
./target/release/lumen-cli --disasm script.luau     # print the compiled bytecode
./target/release/lumen-luau --conformance script.luau
```

Errors print the message and a stack trace to stderr and exit with status 1.

### GDScript and Pascal Script

```sh
./target/release/lumen-cli script.gd                # runs main() (or test())
./target/release/lumen-cli --check script.pas       # only compile
./target/release/lumen-cli script.pas OnTick 5      # the main block, then OnTick(5)
```

`-p lumen-gdscript` and `-p lumen-pascal` build standalone binaries with the same options.

### Shared JIT switches

The shared JIT serves every language and reads `LUMEN_VM_JIT`: `0` or `off` disables it, `eager`
compiles every function at its first entry or loop backedge, and `sync` compiles hot code on the thread
that runs it. Unset, hot functions and loops compile on a worker thread while the program goes on.

`LUMEN_OPT_LEVEL=fast|balanced|speed|size` controls shared IR optimization. The JIT
defaults to `balanced` and native images to `size`. Set `LUMEN_OPT_STATS=1` for pass
timings, IR counts and emitted bytes. See [Shared IR optimization](docs/ir-optimizer.md)
for the level policies, memory contracts and compile-time benchmark.

`LUMEN_VM_JIT=aot-only` runs installed native code with interpreter fallback and
disables runtime compilation. See [Comparing JavaScript execution modes](docs/js-benchmark.md)
for the comparison of the interpreter and compiled programs with QuickJS-ng.

## Correctness checks

| Language | Check | Command |
|---|---|---|
| JavaScript | test262 | `scripts/test262-clone.sh` once, then `scripts/run-test262.sh` (`LUMEN_TIER=bytecode` or `interp` for a tier) |
| JavaScript | tier differential fuzzer | `cargo run --release -p lumen-difftest -- --count 2000` |
| Luau and Lua | differential fuzzer (native code, slices, hidden constants) | `cargo run --profile fast -p lumen-difftest -- --lang luau --count 100000` |
| JavaScript | Node compatibility | `scripts/node-compat-clone.sh`, `scripts/run-node-compat.sh` (`crates/node-compat-runner`) |
| Python | end-to-end corpus against CPython output | `cargo test -p lumen-py --test corpus` (`LUMEN_PY_CORPUS_FILTER=substr` for a subset; `scripts/py-corpus.sh`) |
| Python | CPython's own `Lib/test` | `scripts/cpython-fetch.sh`, then `crates/cpython-test-runner` (`--check` against `baseline.txt`) |
| Luau | upstream's conformance scripts, vendored unmodified | `cargo test -p lumen-luau --test conformance` |
| Luau | JIT inline paths, other unit tests | `cargo test -p lumen-luau` |
| GDScript | Godot's test scripts, vendored | `cargo test -p lumen-gdscript --test conformance` |
| Pascal Script | scripts with recorded output, the embedding guide | `cargo test -p lumen-pascal` |
| All | the same program in every language, interpreted and compiled | `scripts/crosstest` ([README](scripts/crosstest/README.md)) |
| All | no language after Lumen IR | `cargo test -p lumen-vm --features llvm,aot-dynamic-lowering --test boundary` |
| Shared core | toy-language tests and benchmarks | `cargo test -p lumen-vm`, `cargo bench -p lumen-vm --bench bytecode --profile fast` |

Use the debug or `fast` profile for test builds and run with a timeout; do not build test suites
with the fat-LTO release profile.

The JS execution tiers are also held together by a differential fuzzer: every generated program
runs in both tiers, which must agree on the completion value, thrown errors, the observable
side-effect trace, and final global state. Divergences are delta-minimized into a regression
corpus that replays on every run.

```sh
scripts/test262-clone.sh    # one-time: clone the suite into ./test262
scripts/run-test262.sh      # run it (see crates/test262-runner for env knobs)
LUMEN_TIER=bytecode scripts/run-test262.sh    # same suite against the bytecode tier
```

Per-language status and known gaps: [JS](docs/languages/js.md), [Python](docs/languages/python.md),
[Luau](docs/languages/luau.md), [GDScript](docs/languages/gdscript.md),
[Pascal Script](docs/languages/pascal.md).

## Embedding and hosting

[docs/embedding.md](docs/embedding.md) shows how to run each language from Rust.
[docs/security.md](docs/security.md) shows how to decide what its scripts reach.

- **`lumen-js` with feature `embed`**: native-function registration, a typed host-state slot,
  event-loop hooks, `Ctx` and `JsHost` for `lumen-bind`, without reaching into the interpreter.
- **`lumen-bind`**: declare a native once (`#[lumen_bind::op]`, `#[class]`, `#[module]`) and every
  language exposes it with its own names, arity, signature text and argument errors. Ahead-of-time
  compiled programs can call the same modules. See [docs/bind.md](docs/bind.md).
- **`lumen-py`**: `lumen_py::Interp`. `crates/lumen-py/tests/dual_lang.rs` binds one module into both
  the JS engine and Python.
- **`lumen-luau`**: `Runtime::new()`, `load`, `run_main`; natives take `&mut LuauCtx`.
- **`lumen-gdscript`** and **`lumen-pascal`**: a `Runtime` each. Pascal's fires typed events into scripts.
- **`lumen-wasm`**: the engine and, with `--features runtime`, the whole runtime for the browser.
- **`lumen-aot`**: JS bundled ahead of time for embedders ([docs/aot.md](docs/aot.md)).

## The JavaScript runtime

The `embed` API of the engine exposes enough for a runtime to be assembled from independent op
crates. On top of that:

- **Event loop** (`lumen-runtime`): one thread owns the engine, which is `!Send`. Sockets, pipes and
  processes are sources on a readiness reactor (`lumen_os::reactor`); blocking work such as file
  access runs on a thread pool and completes back to the loop. Each turn drains microtasks, queued
  callbacks, due timers and the completions that have arrived, then blocks until the next event. A
  native task keeps the async context it was started in, so `AsyncLocalStorage` holds across I/O.
- **Timers** (`lumen-timers`): `setTimeout`, `setInterval`, `setImmediate` and their `clear`
  functions.
- **Filesystem**: `node:fs` (sync, callback and promise APIs) over `lumen_os::vfs`, the interface the
  Python runtime shares: the OS natively, an in-memory tree on wasm, or what an
  [`Access`](docs/security.md#files) allows.
- **Web platform** (`lumen-web`, `lumen-host`): events, `AbortController`, encoding,
  `structuredClone`, `URL`, `URLPattern`, `Blob`, streams, `performance`, Web Crypto, workers,
  `fetch`, `WebSocket`, `EventSource` and WebAssembly. The checklist at the top of
  `crates/lumen-web/src/lib.rs` says what is deferred.

  `fetch` speaks HTTP/1.1, and verified HTTPS through `lumen-tls` (system OpenSSL loaded at run time
  on desktop Unix; rustls with the operating system's certificate store on Windows and Android). It
  opens a connection per request.

  `Lumen.serve((request) => Response)` is an HTTP/1.1 **server** with the convention of Deno, Bun and
  Workers, so a Hono app runs with `Lumen.serve(app.fetch)`. Its sockets are on the loop's reactor.
  Every response is `Connection: close`, bodies are buffered, and there is no TLS (see
  `crates/lumen-web/src/server.rs` and `examples/hono-app`).

- **Modules, CommonJS and ESM.** `lumen-cli` picks the module kind the way Node does: `.mjs` is ESM,
  `.cjs` is CommonJS, `.js` follows the nearest `package.json` `"type"`. ES modules run through the
  engine's module graph (linking, top-level `await`). Specifiers resolve against disk and
  `node_modules`, `node:` builtins are importable with named imports, and CommonJS packages interop by
  default export. Package `exports` support ordered conditions, arrays, exact keys and single-star
  patterns with Node's precedence. Private `#` imports support exact keys with a relative target;
  patterns and external targets are deferred, as are named imports from a CommonJS package.

- **`node:` compatibility** (`lumen-node`): `Buffer`, streams, `net`, `http`, `https`, `http2`, `tls`,
  `dgram`, `child_process`, `cluster`, `worker_threads`, `crypto`, `zlib`, `vm`, `readline`,
  `node:test` and more, so packages written against Node run. The checklist at the top of
  `crates/lumen-node/src/lib.rs` lists deferred pieces, and `crates/node-compat-runner` runs Node's own
  tests. Some limits:
  - `fs.globSync` supports wildcards, globstars, character classes and brace alternatives inside one
    segment. Extglobs, braces across directories and options other than `cwd`, `exclude` and
    `withFileTypes` throw.
  - `node:sqlite` has the synchronous `DatabaseSync` and `StatementSync` API and scalar functions.
    Authorizers, aggregate functions, sessions, backup and custom limits are missing. The library is the
    system's, or the one `LUMEN_SQLITE_LIBRARY` names; the feature `bundled-sqlite` links a copy.
  - **Native addons**: `require('./addon.node')` loads the library and resolves its `napi_*` symbols
    against the Lumen executable, as `node` does. Values, functions, classes, references, object wrap,
    promises, buffers, cleanup hooks and threadsafe functions work. Async work runs inline,
    finalizers of wrapped objects do not run, and part of the N-API is missing. An addon has the
    rights of the process ([security](docs/security.md#capabilities)). See `examples/native-addon`.

  **`vite build` runs on Lumen** (`examples/vite-app`): a full Vite production build, bundling
  through Rollup's native addon and transforming with esbuild's service process.

- **REPL and CLI** (`lumen-repl`, `lumen-cli`): an interactive shell with one realm, multi-line input,
  top-level `await`, and timers and promises that settle before the next prompt. Lines are read
  without editing; use `rlwrap` for arrows and history.

- **Browser** (`lumen-wasm`, feature `runtime`): `lumen-runtime` builds for
  `wasm32-unknown-unknown` and runs in a Worker: Buffer, crypto, zlib, timers, streams and
  `node:fs` over an in-memory file system, with `fetch` and `WebSocket` bridged to the page's own.
  Sockets, subprocesses, native addons and SQLite throw `ERR_NOT_SUPPORTED_IN_BROWSER`. See
  [docs/browser-runtime.md](docs/browser-runtime.md) and `crates/lumen-wasm/example`.

## Workspace crates

```
Languages
lumen-js       the JavaScript / TypeScript engine; feature `embed` is the embedder API; `lumen` binary (test262 host)
lumen-py       Python and its `lumen-py` CLI
lumen-luau     Luau and its `lumen-luau` CLI
lumen-gdscript GDScript and its `lumen-gdscript` CLI
lumen-pascal   Pascal Script and its `lumen-pascal` CLI

Shared core
lumen-vm       heap, collector, strings, containers, frames/coroutines, Lumen IR, bytecode loop, JIT front end, runtime of compiled programs
lumen-codegen  typed low-level IR (codegen IR), its passes and Lumen's own x86-64 / AArch64 / ARM / wasm machine code emitters
lumen-llvm     turns codegen IR into LLVM IR, and that into native code
lumen-bind     language-neutral native-binding framework (`#[op]`, `#[class]`, `#[module]`)
lumen-common   engine-neutral, OS-free code: bigint, Unicode, byte codecs, civil dates, tz tables, hashes, compression
lumen-os       engine-neutral OS services: access policy, files, the `vfs` backends, sockets, processes, scheduler, reactor, executable memory, errno
lumen-crypto   asymmetric crypto and bignum operations behind one backend trait
lumen-tls      TLS transport for https, tls, fetch and WebSocket clients
lumen-dap      Debug Adapter Protocol server for the shared bytecode loop

JavaScript runtime
lumen-host     substrate: OpState, extensions, thread pool and callbacks; native Blob, events, messaging, workers, network
lumen-timers   setTimeout/setInterval/setImmediate
lumen-web      WinterTC Minimum Common API (URL, crypto, fetch, WebAssembly, ...)
lumen-webstreams  host-independent WHATWG Streams
lumen-node     node: compatibility (require, node:* modules, Buffer, N-API)
lumen-runtime  the event loop; assembles the op crates; console + process
lumen-repl     interactive shell
lumen-cli      the command line for every language (binary `lumen-cli`)
lumen-aot      JS bundles for embedders and standalone packaging
lumen-exe-runtime  static runtime entry for linker-produced standalone apps
lumen-wasm     wasm build of the engine; with `--features runtime`, `RuntimeSession`: the runtime in a browser
lumen-html, lumen-html-text, lumen-html-image, lumen-html-js   HTML document core, text shaping, image replay, DOM bindings

Testing
test262-runner         conformance harness (parallel workers over ./test262)
node-compat-runner     Node compatibility suite runner
cpython-test-runner    CPython `Lib/test` runner for lumen-py
lumen-difftest         differential fuzzer for the JS tiers and for Luau / Lua
```

The JS runtime graph is a strict DAG: `lumen-js <- lumen-host <- {op crates} <- lumen-runtime <-
lumen-repl <- lumen-cli`, so each op crate can be worked on in isolation. The language crates
depend on the shared core, never the reverse; `lumen-common` and `lumen-os` depend on no
language.

## Benchmarks

For warm Map/Set build and lookup scaling at 100, 1,000, and 10,000 keys, run
`cargo bench -p lumen-js --bench collections`. Functions are defined once and reused
across samples; the small invocation expression still passes through `Engine::eval`.

```sh
scripts/run-v8bench.sh      # classic V8 suite (v8-v7) on lumen; downloads on first run
scripts/bench-compare.sh    # same suite on node + bun + lumen, as a markdown table

git clone https://github.com/chromium/octane.git ../octane   # one-time: Octane checkout
scripts/run-octane.sh                    # full Octane suite
scripts/run-octane.sh richards crypto    # selected benchmarks

git clone https://github.com/v8/web-tooling-benchmark ../web-tooling-benchmark   # one-time: checkout
(cd ../web-tooling-benchmark && npm install)                                     # one-time: build dist/cli.js
scripts/run-web-tooling.sh                    # full suite (babel, terser, acorn, etc.)
scripts/run-web-tooling.sh --only babel       # rebuild dist/cli.js for one selected benchmark
WEB_TOOLING_BENCHMARK_DIR=/path/to/web-tooling-benchmark scripts/run-web-tooling.sh --only terser
```

Octane is expected at `../octane` by default; set `OCTANE=/path/to/octane` to override.

Web Tooling Benchmark is expected at `../web-tooling-benchmark` by default;
set `WEB_TOOLING_BENCHMARK_DIR=/path/to/web-tooling-benchmark` to override. The
upstream CLI bundle does not support runtime benchmark selection; `--only <name>`
rebuilds `dist/cli.js` in that checkout with webpack's build-time selector
(`npx webpack --env.only=<name>`) before running lumen. The full suite is a
many-hours run on current lumen builds; prefer `--only <name>` while iterating.

### ARES-6

```sh
# one-time: provide an ARES-6 checkout outside this repo
# the default lookup is the sibling ../ARES-6; ARES6=... overrides it
scripts/run-ares6.sh                    # full ARES-6 suite
scripts/run-ares6.sh air basic          # selected workloads: air, basic, babylon, ml
ARES6=/path/to/ARES-6 scripts/run-ares6.sh babylon ml
```

ARES-6 sources are not vendored here. The runner expects a checkout at `../ARES-6` by default; set `ARES6=/path/to/ARES-6` to point at another checkout.

The reported `summary:` is the ARES-6 geomean in milliseconds, so lower is better. A selected run reports a partial geomean over only the selected workloads, which is useful for local iteration but is not the official full-suite ARES-6 score. If a workload fails, or if the expected metric and completion lines are missing, `scripts/run-ares6.sh` exits nonzero instead of hiding the failure.

The full suite takes long; use selected workloads for quicker local checks.

## Documentation

[docs/README.md](docs/README.md) indexes everything. Start with
[docs/architecture.md](docs/architecture.md), the per-language pages in `docs/languages/`, and
[docs/lumen-vm.md](docs/lumen-vm.md) for the shared core. [docs/roadmap.md](docs/roadmap.md) lists
what is next. Project rules for contributors and agents are in [CLAUDE.md](CLAUDE.md).
