# lumen

Lumen is one engine that hosts several languages on shared infrastructure, plus a runtime
(event loop, Node and Web APIs) built on top of the JavaScript host.

- **JavaScript / TypeScript** (`crates/lumen`): a from-scratch engine, test262-complete.
- **Python** (`crates/lumen-py`): a from-scratch implementation targeting CPython 3.14 semantics.
- **Luau** (`crates/lumen-luau`): a from-scratch Luau implementation, checked against upstream
  Luau's own conformance scripts.

All three keep only their language semantics (parser, compiler, value model, standard library).
The heap, cycle collector, strings, containers, frames, coroutines and the bytecode loop and JIT
live once in the shared core `crates/lumen-vm`; algorithms that do not depend on a language live
in `crates/lumen-common`, OS access in `crates/lumen-os`, and native functions are declared once
for every language with `crates/lumen-bind`. See [docs/architecture.md](docs/architecture.md).

The engine crates stay std-only; the Node runtime uses `libc` on Unix for portable kernel
file-descriptor interoperability and does not use `tokio`, `mio`, `rustyline` or `serde`.
`unsafe` is concentrated in the object heap (`lumen-vm`), the inline-cache and JIT fast paths,
and the N-API addon loader's `dlopen` bridge.

Extracted from, and used by, the [GerardSmit/browser](https://github.com/GerardSmit/browser)
engine as its JS backend (`backend-lumen`), with full git history.

## Languages and status

| | JavaScript / TypeScript | Python | Luau |
|---|---|---|---|
| Crate | `crates/lumen` | `crates/lumen-py` | `crates/lumen-luau` |
| Executes on | its own stack-bytecode interpreter and JIT (default); the shared loop behind a feature | its own bytecode VM on the shared heap and collector | the shared register bytecode loop and JIT |
| Semantics target | ECMAScript (latest), TypeScript syntax parsed | CPython 3.14 | Luau release 750 |
| Reference check | test262: 53,577/53,577, on the bytecode tier and `LUMEN_TIER=interp` | corpus compared with CPython output; CPython's own `Lib/test` | 53 of 55 runnable upstream conformance scripts |
| CLI | `lumen-cli` (all languages); `lumen` (test262 host) | `lumen-cli`, `lumen-py` | `lumen-cli`, `lumen-luau` |
| Page | [docs/languages/js.md](docs/languages/js.md) | [docs/languages/python.md](docs/languages/python.md) | [docs/languages/luau.md](docs/languages/luau.md) |

- **JavaScript.** Passes 100% of [tc39/test262](https://github.com/tc39/test262) (53,577/53,577,
  including annexB, intl402 and staging). One test is skipped:
  `annexB/.../block-decl-func-skip-arguments.js` predates the current
  FunctionDeclarationInstantiation text and contradicts two SpiderMonkey staging tests (and V8).
  JS is moving onto the shared bytecode loop and JIT behind a performance gate; today the shared
  loop is opt-in and slower on v8-v7 (see [docs/languages/js.md](docs/languages/js.md)).
- **Python.** CPython 3.14.8's standard library is vendored unmodified; the interpreter, builtin
  types and the C-implemented modules are Rust. The end-to-end corpus (`crates/lumen-py/tests/py`,
  356 scripts) lists 13 known failures in `expected-failures.txt`: 12 wait for t-strings (PEP 750,
  which 3.14's `annotationlib` uses) and one was written for 3.12 opcodes. Python's heap and cycle
  collector already run on `lumen-vm`; its bytecode VM does not yet.
- **Luau.** 53 of the 55 upstream conformance scripts that Lumen can run pass; 3 more are skipped
  (below). The two failures are `debugger`, which needs dispatch-loop debugging hooks (line
  breakpoints, single-step, `lua_getlocal`) that are not implemented, and `types`, which compares
  the globals against the type checker's builtin definitions; Lumen has no type checker. The
  skipped scripts are `native`, `native_atomic_calls` and `native_types`: upstream's runner runs
  them only when native code generation is available and enabled, and Lumen's native tier is the
  shared JIT, not upstream's codegen. The 53/55 result is the same in debug and `fast` builds with
  the JIT normal and eager.

## Architecture at a glance

```
  JS front end            Python front end          Luau front end
  lexer/parser/compiler   lexer/parser/compiler     lexer/parser/compiler
  (stack bytecode;        (own bytecode)            (shared register ISA +
   shared ISA behind a                                extension ops)
   feature)
        |                       |                          |
        v                       v                          v
  +-------------------------------------------------------------------+
  | lumen-vm                                                          |
  |  bytecode: register ISA, dispatch loop (generic over `Lang`),     |
  |            shared JIT front end (JitSpec / TableSpec) -> lumen-codegen
  |  exec:     frames, handlers, coroutines, tiering, inline caches   |
  |  table:    ordered map, dense array, shapes                       |
  |  string:   refcounted byte core, ropes, views                     |
  |  value:    layout contract, NaN-box packing                       |
  |  heap + collect: Gc<T> slab heap, cycle collector, generations    |
  +-------------------------------------------------------------------+
        |                                          |
        v                                          v
  lumen-common (language-neutral algorithms,   lumen-os (files, vfs, sockets,
  no OS calls: bigint, Unicode, codecs,        processes, scheduler, reactor,
  dates, time zones, hashing, compression)     executable memory)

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
source — see below.



## Build and run

### One CLI for every language

`lumen-cli` runs JavaScript/TypeScript, Python and Luau. The script's extension picks the
language (`.js .mjs .cjs .ts .mts .cts .jsx .tsx`: JS, `.py`: Python, `.luau .lua`: Luau), else
its `#!` line (`python3`, `lua`, `node`, ...), else JS. `--lang js|py|luau` (aliases `javascript`,
`ts`, `python`, `lua`) overrides that, and also picks the language of `-e`, stdin and the REPL,
which default to JS.

```sh
cargo build --release -p lumen-cli
./target/release/lumen-cli file.js [args]          # run a script (JS: to loop quiescence)
./target/release/lumen-cli script.py [args]        # Python: sys.argv
./target/release/lumen-cli script.luau [args]      # Luau: `...` and `arg`
./target/release/lumen-cli -e 'code'               # evaluate a string (JS)
./target/release/lumen-cli --lang py -c 'print(1)' # -e or -c for Python
./target/release/lumen-cli --lang luau - < x.luau  # run standard input
./target/release/lumen-cli                         # JS REPL (or: lumen-cli repl)
./target/release/lumen-cli --lang py               # Python REPL; --lang luau for Luau
./target/release/lumen-cli --version               # version and the languages built in
```

Exit codes and uncaught-error output follow each language (`Uncaught ...` for JS, a traceback
for Python, the message and `stacktrace:` for Luau). Language-specific flags work when that
language is selected (`-m module` for Python, `--disasm` for Luau); the AOT and packaging commands
(`compile`, `target`, `upload`, ...) and `typed` are JS-only. Cargo features `py` and `luau` (on
by default) build those languages in; selecting one that is left out fails with "built without
Python support". `lumen-py` and `lumen-luau` remain as standalone binaries over the same library
entry points (`lumen_py::run_main`, `lumen_luau::cli::run`). The binary becomes `lumen` once
`crates/lumen` is renamed to `crates/lumen-js` and the test262 host gets its own name.

### JavaScript

See above for running scripts and the REPL.

For memory-sanitizer diagnostics, building `lumen-cli` with `--features system-allocator`
uses Rust's system allocator instead of the size-class cache. This lets AddressSanitizer
observe individual frees and detect use-after-free inside Rust/host code; generated JIT
instructions are not sanitizer-instrumented. The feature is off by default and does not
change the normal runtime's allocator. With a nightly toolchain, an example build is:

```sh
RUSTFLAGS='-Zsanitizer=address -Cforce-frame-pointers=yes -Cdebuginfo=1' cargo +nightly build --profile fast --target aarch64-apple-darwin -p lumen-cli --features system-allocator
```

When building from Hashset, run this through its bounded Cargo wrapper and the shared target.
The size-class allocator's `mem-stats` allocation counters are unavailable in this mode.

With the normal allocator, `--features mem-stats` plus `LUMEN_MEM_STATS=1` prints a
memory breakdown at normal exit. Add `LUMEN_MEM_GC=1` to report at GC checkpoints
as well, useful when a constrained VM kills the process before exit. This diagnostic
walks the realm and is off by default. Major object sweeps or substantial cold-function
body retirement drain the allocator cache at most once per second per thread; macOS pressure relief
and glibc `malloc_trim` return unused pages where available. Musl and Android do not link
the glibc-only symbol.

Completed module initialization ASTs are released after success or terminal failure.
Live exports, their closures and environments, source positions, dependency ordering,
top-level-await metadata and cached errors survive. A module parked at an await keeps
its initialization body until settlement; imports never rerun a completed body.

Direct JIT calls use an interpreter-owned shadow stack. Every active frame carries its
owner's stack pointer; compiled code never embeds a coroutine pool thread's TLS address.
This prevents independent worker engines from sharing call records when cached code runs
on another thread. Storage is allocated lazily, bounded to 4 MiB per interpreter on 64-bit
Unix and 1 MiB on Windows/32-bit targets, and released with its interpreter. Untouched OS
pages consume no physical memory; a heap fallback keeps the same byte bound.

The engine also ships a minimal standalone shell (the test262 host, no runtime/host APIs):

```sh
cargo build --release -p lumen --bin lumen
./target/release/lumen file.js [more.js ...]
```


Tier selection (JS): `--tier=interp|bytecode` (**bytecode is the default**; `jit` is accepted as
an alias for it) or `LUMEN_TIER=interp` to force the reference tree-walker. Functions tier up
after a call-count threshold, immediately if the body contains a loop. JIT switches:
`LUMEN_NO_JIT`, `LUMEN_JIT_EAGER`, `LUMEN_TIER_LOG`, `LUMEN_JIT_DUMP=<dir>`.

Feature flags of the engine crate: `intl` (default on, ~3 MB of the release binary; build with
`--no-default-features` for a small engine without `Intl`), `jit`, `typed`, `aot-native`,
`embed`, `shared-loop` (below).

**JS on the shared loop** is off by default. Build with the `shared-loop` feature and run with
`LUMEN_JS_LOOP=shared` (unset or `legacy` keeps the JS interpreter and JIT);
`LUMEN_JS_LOOP_LOG=1` prints why a function stayed on the legacy interpreter:

```sh
cargo build --release -p lumen-cli --features lumen/shared-loop
LUMEN_JS_LOOP=shared ./target/release/lumen-cli file.js
```

### Python

```sh
cargo build --release -p lumen-cli         # or -p lumen-py for the standalone `lumen-py`
./target/release/lumen-cli script.py [args]
./target/release/lumen-cli --lang py -c 'print(1 + 1)'
./target/release/lumen-cli -m module [args]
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

### Shared JIT switches

The shared JIT (Luau, and JS on the shared loop) reads `LUMEN_VM_JIT`: `0` or `off` disables it,
`eager` compiles every function at its first entry or loop backedge, `background` compiles on a
worker thread; unset compiles after a call-count threshold and enters loops by OSR.

## Correctness checks

| Language | Check | Command |
|---|---|---|
| JavaScript | test262 | `scripts/test262-clone.sh` once, then `scripts/run-test262.sh` (`LUMEN_TIER=bytecode` or `interp` for a tier) |
| JavaScript | tier differential fuzzer | `cargo run --release -p lumen-difftest -- --count 2000` |
| JavaScript | Node compatibility | `scripts/node-compat-clone.sh`, `scripts/run-node-compat.sh` (`crates/node-compat-runner`) |
| Python | end-to-end corpus against CPython output | `cargo test -p lumen-py --test corpus` (`LUMEN_PY_CORPUS_FILTER=substr` for a subset; `scripts/py-corpus.sh`) |
| Python | CPython's own `Lib/test` | `scripts/cpython-fetch.sh`, then `crates/cpython-test-runner` (`--check` against `baseline.txt`) |
| Luau | upstream's conformance scripts, vendored unmodified | `cargo test -p lumen-luau --test conformance` |
| Luau | JIT inline paths, other unit tests | `cargo test -p lumen-luau` |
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
[Luau](docs/languages/luau.md).

## Embedding and hosting

- **`lumen` with feature `embed`**: a curated API (native-function registration, a typed
  host-state slot, event-loop hooks, `Ctx`, `JsHost` for `lumen-bind`) that a runtime layer uses
  without reaching into the interpreter. The embedder surface also covers a native ARM64 JIT
  memory backend, a soft-float helper ABI, a collection API and a timer-only installation
  without the hosted filesystem and thread substrate.
- **`lumen-bind`**: declare a native once (`#[lumen_bind::op]`, `#[class]`, `#[module]`) and every
  language host exposes it with its own names, arity, signature text and argument errors. Hosts:
  JS (`lumen::embed`), Python (`lumen-py`), Luau (`lumen-luau`, `bind.rs`). The Luau host is
  1-based: positions go through `lumen_bind::Index`.
- **`lumen-py`** is a library too (`lumen_py::vm::Interp`); `crates/lumen-py/tests/dual_lang.rs`
  binds one module into both the JS engine and Python.
- **`lumen-luau`**: `Runtime::new()`, `load`, `run_main`; natives take `&mut LuauCtx`.
- **`lumen-wasm`**: the engine and, with `--features runtime`, the whole runtime for the browser.
- **`lumen-aot`**: ahead-of-time compiled JS for embedders ([docs/aot.md](docs/aot.md)).

## The JavaScript runtime


A curated `embed` API on the engine exposes just enough — native-function registration, a
typed host-state slot, and event-loop hooks — for a runtime layer to be assembled from
independent op crates, without leaking the interpreter's internals into the published API.
On top of that:

- **Event loop** (`lumen-runtime`) — a single loop thread owns the (`!Send`) engine; blocking
  work runs on a std thread pool and completes back over `mpsc`. No epoll/kqueue reactor
  (that would need raw syscalls); the thread-pool-plus-completion model is libuv's own fs
  strategy. Each turn drains microtasks, queued callbacks, due timers, and I/O completions,
  then blocks until the next event. Native task registration captures the admitting immutable
  async-context frame and restores it for decoder/callback delivery, so raw I/O callbacks
  retain AsyncLocalStorage state just as promise continuations do.
- **Timers** (`lumen-timers`) — `setTimeout`/`setInterval`/`clearTimeout`/`clearInterval`/
  `setImmediate`, plus `queueMicrotask`.
- **`console` and `process`** — streaming `console.*`; `process.argv`/`env`/`platform`/
  `cwd()`/`exit()`/`nextTick()`.
- **Filesystem** — `node:fs` (sync, callback and promise APIs, the async forms on the thread
  pool) over `lumen_os::vfs`, the file-system interface the Python runtime shares: the OS
  natively, an in-memory tree on wasm.
- **Web platform** (`lumen-web`) — a growing slice of the WinterTC Minimum Common API:
  `Event`/`EventTarget`/`CustomEvent`/`AbortController`/`AbortSignal`/`DOMException`,
  `TextEncoder`/`TextDecoder` (UTF-8 and WHATWG Windows-1252 labels), `atob`/`btoa`, `structuredClone`, `URL`/`URLSearchParams`,
  `performance.now()`, `crypto.getRandomValues`/`randomUUID`/`subtle.digest` (SHA-256), and
  `fetch`/`Headers`/`Request`/`Response`. See the checklist at the top of
  `crates/lumen-web/src/lib.rs` for what's implemented vs. deferred (streams, `Blob`/
  `FormData`, `URLPattern`, …).

  `fetch` speaks HTTP/1.1 over `std::net`, and verified HTTPS through `lumen-tls` (system
  OpenSSL loaded at run time on desktop Unix; rustls with the operating system's certificate
  store on Windows and Android).

  `Lumen.serve((request) => Response)` is the matching HTTP/1.1 **server** — not a WinterTC API,
  but the cross-runtime `serve(handler)` convention (Deno/Bun/Workers), so a Hono app runs with
  `Lumen.serve(app.fetch)`. v1 is single-accept, `Connection: close`, buffered bodies, http only
  (see `crates/lumen-web/src/server.rs`). Cold-start and usage: `examples/hono-app`.

- **Modules — both CommonJS and ESM.** `lumen-cli` picks the module kind the way Node does:
  `.mjs` is ESM, `.cjs` is CommonJS, `.js` follows the nearest `package.json` `"type"`.
  The CommonJS loader also keeps `.cjs` dependencies CommonJS inside `"type": "module"`
  packages, including callable `module.exports` with attached factory methods (as Jiti uses).
  ES modules run through the engine's real module graph (linking, top-level `await`); `import`
  specifiers resolve against disk and `node_modules`, `node:` builtins are importable
  (named imports included), and CommonJS packages interop by default export. CommonJS files
  run as the program entry with `require.main === module`.
  Package metadata reads root fields; exact ESM export subpaths and root exports stay separate.
  Exact relative package-private `#` imports support ordered `node`/`import`/`default`
  conditions: unmatched nested conditions continue to later siblings; null blocks resolution.
  Explicit exports suppress legacy entry fallback. Ordered arrays skip unmatched/null/invalid
  targets, without retrying later targets for missing files. ESM and CommonJS package subpaths
  support exact keys and single-star exports with exact-key and most-specific-pattern precedence.
  Pattern private imports and external private targets remain deferred.
  `require.resolve.paths()` reports the actual local ancestor lookup directories, returns null
  for builtins and the require's base directory for relative requests; global lookup directories
  are not advertised because this resolver does not search them.

- **`node:` compatibility** (`lumen-node`) — a CommonJS `require` with `node_modules`
  resolution and the module wrapper, `package.json` `main`/`exports`, the `node:path`/
  `node:os`/`node:fs` builtins, and `Buffer`, so packages written against the `node:` surface
  run. See the checklist at the top of `crates/lumen-node/src/lib.rs` for the deferred pieces
  (full export validation, the full N-API surface).

  `fs.globSync` walks real directories with a scoped cwd, pattern arrays, exclusions and
  Dirent results. It reuses the path matcher for wildcards, whole-segment globstars,
  character classes and same-segment brace alternatives; hidden paths require explicit
  dot segments. Extglobs, braces spanning directories and extra options throw unsupported
  errors; exclude callbacks currently require a globstar pattern. Symlink directories
  found during traversal are never descended, while explicit literal prefixes follow the
  ordinary filesystem lookup. Results use memory proportional to
  matches plus pending directory entries; no persistent scan cache is retained.

  `worker_threads.MessageChannel` uses native endpoint queues, Node/EventTarget listeners,
  synchronous `receiveMessageOnPort`, ref/unref/hasRef and close events. Worker messages
  transfer exclusive MessagePort ownership and share genuine SharedArrayBuffer backing via
  native capability envelopes; queued messages survive transfer. Fixed-size ordinary ArrayBuffers
  transfer through owned byte payloads and detach their sender backing only after validation;
  Buffer/subclass views decode to their intrinsic typed-array kind, preserving offsets and aliases.
  Numeric wire indexes only
  access capabilities admitted with that message, and each envelope caps attachments at 1024.
  Shared Atomics wait/notify checks and waiter registration prevent lost wakeups. Unsupported
  transfer types, resizable ordinary buffers and growable shared buffers throw. Ref state uses real timer handles;
  active ports poll at one millisecond, and close/transfer releases those handles. Queues,
  port handles awaiting explicit close and the engine's existing global shared-buffer registry
  have no automatic resource quota or finalizer: production resource limits remain necessary.

  String views created by pooled coroutine threads register with their owning driver,
  so return/drop/compaction uses one registry. Microtask drains defer moving view bytes while
  a started OS coroutine can retain parked native stack borrows; completion permits compaction.
  Lazy tagged-template identities also follow the driver, preventing a worker's cached template
  from aliasing an unrelated driver template. Module namespace metadata pins its object and
  retires with it during collection. Node `.js` worker entries honor package `type: module`,
  including suspended top-level await. `URL.parse()` follows the
  [URL Standard](https://url.spec.whatwg.org/#dom-url-parse), returning a live URL or null while
  preserving argument coercion errors.
  `worker_threads.SHARE_ENV` explicitly shares realm-owned environment backing with a child;
  ordinary workers keep copied state and nested sharing remains within its parent group.
  It never writes the embedder's OS environment. Each backing caps 16384 keys and 16 MiB;
  writes/deletions/enumeration and property descriptors see the same synchronized store.
  Local `structuredClone` transfers Node ports through native attachments, validates before
  getters and commits ownership only after successful serialization. Local shared-buffer
  clones retain genuine shared backing. Port polling drains queued messages before peer close.

  Synchronous `module.registerHooks` load hooks preserve CommonJS/ESM filename policy when
  their format is unspecified. An explicit `module` format and a transformed ESM source run
  through the module loader with relative imports and live namespace exports intact.

  `node:sqlite` supplies the core synchronous `DatabaseSync`/`StatementSync` API over the real
  native SQLite backend, including named/positional bindings, BigInt reads, iteration and native
  transaction state, location and column metadata. Double-quoted string literals and defensive
  mode use native connection flags. `LUMEN_SQLITE_LIBRARY` explicitly selects a library before the first open;
  its reported SQLite version is never overridden. Scalar `DatabaseSync.function` registrations
  retain their native API and JS callback until replacement/close, support BigInt arguments,
  varargs, deterministic/direct-only flags, and preserve thrown JS values. Registry admission
  caps at 256 name/arity entries per database; executing statements cannot be reentered or
  freed, while nested independent queries are supported. Callback engine pointers are bound
  at each step/exec, including after runtime moves. Authorizers, aggregate functions, sessions,
  backup, custom limits and enabling/loading extensions are not implemented; explicit unsupported
  constructor requests are rejected. `enableLoadExtension(false)` disables the real native
  connection API (or requires native proof that extension loading was compiled out), and
  databases created without extension permission reject attempts to enable/load extensions. Statements remain native-owned until
  the database closes; automatic statement finalization is not yet provided.

  **Native addons** load too: `require('./addon.node')` dlopens the compiled library and runs its
  N-API registration, resolving the addon's `napi_*` symbols against the lumen executable — the
  same mechanism the `node` binary uses. The N-API surface is implemented from scratch (values,
  properties, functions, callbacks, errors, references, object wrap, classes, promises, buffers,
  typed arrays, async work); the loader reaches `dlopen`/`dlsym` through raw `extern "C"`
  declarations. A realm owns one stable environment; calls refresh its engine pointer and
  delimit temporary handles. Registration and addon callbacks run on the realm driver thread,
  including calls made from nested pooled async/generator coroutines. Cleanup hooks run in
  reverse order before library unload. Threadsafe functions queue native payloads for owner-loop
  delivery with ref/unref and abort/backpressure: at most 128 per realm and 4096 queued payload
  pointers each. Native producers must join in cleanup; a producer surviving teardown prevents
  its context finalizer from running. Object-wrap GC finalizers and the full N-API surface remain
  incomplete; async-work execution is currently inline. Native addons have ambient machine-code
  authority and require external isolation for untrusted use. See `examples/native-addon`.

  Unix filesystem operations accept addon-opened descriptors through temporary CLOEXEC duplicates;
  only an explicit close takes ownership of closing the original. Standard streams retain realm
  routing. Same-runtime Unix subprocesses support a dedicated duplex IPC fd with JSON or
  structured-clone serialization, separate from stdout; frames cap at 8 MiB. This Lumen wire
  format is not Node's IPC wire format and is unavailable for foreign executables/Windows.

  `performance.markResourceTiming` records actual caller-supplied fetch measurements and
  notifies resource observers. Its resource buffer defaults to 250 and caps at 4096 entries;
  buffer-full event/overflow queue behavior remains unsupported. `process.getActiveResourcesInfo`
  remains a stub; require normal subprocess exit when checking cleanup.

  **`vite build` runs on lumen** (`examples/vite-app`): a full Vite production build, bundling
  through Rollup's native N-API addon, transforming with esbuild's service subprocess, over
  ESM↔CommonJS interop and the `node:` surface — building `dist/` and exiting cleanly.

- **REPL + CLI** (`lumen-repl`, `lumen-cli`) — an interactive shell with a persistent realm,
  parser-driven incomplete-input detection (multi-line continuation), top-level `await`, and
  loop-to-quiescence so timers and awaited promises settle before the next prompt. Line
  editing is line-buffered (raw-mode/history would need `termios`); use `rlwrap` for arrows
  and history.

- **Browser** (`lumen-wasm`, feature `runtime`) — `lumen-runtime` builds for
  `wasm32-unknown-unknown` and runs in a Worker: the same Buffer, crypto, zlib, timers, streams
  and `node:fs` (over an in-memory file system), with `fetch` and `WebSocket` bridged to the
  page's own. The event loop is single-threaded and driven by the page (`Runtime::run_until_idle`);
  a synchronous host call (`fs.readFileSync` of a remote or OPFS path) suspends the guest through
  a helper Worker and `Atomics.wait`. Sockets, subprocesses, native addons and sqlite throw
  `ERR_NOT_SUPPORTED_IN_BROWSER`. See `docs/browser-runtime.md` and `crates/lumen-wasm/example`.


## Workspace crates

```
Languages
lumen          the JavaScript / TypeScript engine (to be renamed lumen-js); `embed` feature gates the runtime API
lumen-py       the Python implementation and its `lumen-py` CLI
lumen-luau     the Luau implementation and its `lumen-luau` CLI

Shared core
lumen-vm       heap, collector, strings, containers, frames/coroutines, register bytecode loop, shared JIT front end
lumen-codegen  target-neutral SSA IR and x86-64 / AArch64 / ARM / wasm backends
lumen-bind     language-neutral native-binding framework (`#[op]`, `#[class]`, `#[module]`)
lumen-common   engine-neutral, OS-free code: bigint, Unicode, byte codecs, civil dates, tz tables, cycle schedule; optional `hash` / `compress` features
lumen-os       engine-neutral OS services: files, the `vfs` backends (OS, in-memory, overlay), sockets, processes, scheduler, reactor, executable memory, errno
lumen-crypto   asymmetric crypto and bignum operations behind one backend trait
lumen-tls      TLS transport for https, tls, fetch and WebSocket clients

JavaScript runtime
lumen-host     substrate: OpState, ResourceTable, Extension, thread-pool/callback primitives; native Blob, events, messaging, workers, network
lumen-timers   setTimeout/setInterval/queueMicrotask/setImmediate
lumen-web      WinterTC Minimum Common API (Event, URL, crypto, fetch, ...)
lumen-webstreams  host-independent WHATWG Streams
lumen-node     node: compatibility (require, node:path/os/fs, Buffer)
lumen-runtime  the event loop; assembles the op crates; console + process
lumen-repl     interactive shell
lumen-cli      node/deno-style entrypoint (binary `lumen-cli`)
lumen-aot      ahead-of-time compiled JS and standalone packaging
lumen-exe-runtime  static runtime entry for linker-produced standalone apps
lumen-wasm     wasm build of the engine; with `--features runtime`, `RuntimeSession`: the runtime in a browser
lumen-html, lumen-html-text, lumen-html-image, lumen-html-js   HTML document core, text shaping, image replay, DOM bindings

Testing
test262-runner         conformance harness (parallel workers over ./test262)
node-compat-runner     Node compatibility suite runner
cpython-test-runner    CPython `Lib/test` runner for lumen-py
lumen-difftest         differential fuzzer across the two JS execution tiers
```

The JS runtime graph is a strict DAG: `lumen <- lumen-host <- {op crates} <- lumen-runtime <-
lumen-repl <- lumen-cli`, so each op crate can be worked on in isolation. The language crates
depend on the shared core, never the reverse; `lumen-common` and `lumen-os` depend on no
language.


## Benchmarks

For warm Map/Set build and lookup scaling at 100, 1,000, and 10,000 keys, run
`cargo bench -p lumen --bench collections`. Functions are defined once and reused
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

Expect the full suite to take a long time on the current tree-walking engine; use selected workloads for quicker local checks.

### Portable SQLite embedding

`lumen-node`, `lumen-runtime` and `lumen-cli` expose the opt-in `bundled-sqlite` feature.
It links libsqlite3-sys 0.37's SQLite 3.51.3 and resolves the existing opaque-handle API
against static C entry points, including scalar callbacks, serialization and metadata.
Explicit custom-library selection still selects the whole dynamic API table; without the
feature the dependency-free system SQLite behavior is unchanged. Hashset enables the feature
for its embedded runtime. Original OpenClaw WAL-reset version checks are preserved.

The original Discord libopus-wasm codec now passes encode/decode in both main and real worker
realms. Its binary exposed incorrect numeric section ordering and stale completed-if labels;
WASM decoding now bounds section readers and checks DataCount, while branch/result stack
underflow traps rather than panicking. This verifies the codec, not a live voice gateway.


Disposed worker realms run an explicit cycle collection after their Runtime roots
are dropped, before publishing the exit event. The collector uses an uninitialized
interpreter without creating fresh builtin cycles and preserves external value
handles. Completed-worker allocator caches are released too. A panic skips this
collection. `collect_disposed_realms` is for a quiescent driver after realm disposal;
do not call it during active JS evaluation or while borrowing heap objects.
Focused core tests cover repeated closure/scope/prototype reclamation and external
handles; Web, Node and embedded-worker lifecycle checks cover normal/failed exits,
messaging, termination, top-level await and nested environment sharing.

Parsed functions compact their immutable parameter vectors before sharing,
releasing parser growth capacity without changing defaults, patterns, rest
arguments or reflection. `LUMEN_MEM_STATS=1` also enables numeric ESM-loader
retention checkpoints every 4,096 lookups, exposing counts/payload bytes rather
than paths or source. These payload counts exclude allocator overhead.

Main and worker event loops also collect on quiescent waits after substantial
setup allocation. The worker loop retains its cooperative 50-ms stop poll, and
the main loop includes the pending one-second collection deadline alongside
ordinary timers. This lets the follow-up pass release cold function bodies even
when no further message arrives; live closures and callbacks remain rooted.

The coroutine pool keeps at most eight completed helpers warm for immediate
reuse. After one second without a job, an unreserved offer is atomically removed
and its helper exits, dropping native cache, TLS and stack ownership. Checkout
and retirement share a mutex and exact allocation identity: a reserved helper
keeps waiting even when dispatch follows its timeout. Driver TLS is restored
before offering a helper. Active/suspended coroutines are not idle offers and
remain unaffected; this bounds idle retention rather than live concurrency.

Opt-in GC memory reports now include numeric module program state, retained
top-level statement slots and distinct captured source bytes. These describe
ModuleRec ownership, exclude nested AST allocations and never print module
paths or source. Existing completed/deferred/TLA/error and namespace checks
validate that adding the census leaves initialization and live bindings intact.

Immediately called block functions and dynamic/CommonJS wrappers parsed in lazy
mode retain their first validated body plus its original reload context. Cold
collection can release that AST and rebuild it on demand, just like skipped
bodies; explicit eager parsing remains eager. Captured scopes and source text
stay live, so this bounds cold AST retention rather than total source storage.

GNU/Linux opt-in memory checkpoints also report glibc arena allocation/free
bytes and directly mapped allocation bytes through optional `mallinfo2` lookup.
These measure allocator ownership, not RSS or source/AST totals. Older glibc
without that symbol simply omits this report; ordinary builds gain no allocation
headers or hot-path counters.

Suspended coroutine handoffs also drain unused native allocation caches after a
quiet second. They remain suspended with their activation and captured values
intact; cache trimming does not retire an active coroutine or run JavaScript.
Disconnected coroutines retain the existing permanent-park semantics but release
their unused allocation cache first.

Concise arrow expressions now retain reload metadata too. They keep their
validated first AST and original expression range, then reparse with lexical
context after cold collection. Their `expr_body` flag selects the expression
grammar; no synthetic source is allocated. Snapshot version 6 rejects older
format versions cleanly so callers can rebuild/reparse rather than interpret
new expression ranges as blocks.

## Documentation

[docs/README.md](docs/README.md) indexes everything. Start with
[docs/architecture.md](docs/architecture.md), the per-language pages in `docs/languages/`, and
[docs/lumen-vm.md](docs/lumen-vm.md) for the shared core. [docs/roadmap.md](docs/roadmap.md) lists
what is next. Project rules for contributors and agents are in [CLAUDE.md](CLAUDE.md).

