# Roadmap

What is left, by language and for the shared core. Finished work is not listed; the commit log
and [lumen-vm.md](lumen-vm.md) record it. The rule behind the ordering: no language may get slower.
Remaining work on the program format is in [lumen-ir.md](lumen-ir.md#7-remaining-work).

## Shared core and JavaScript

1. **JS on the shared JIT**: calls that are not run in place, general inlining, `Math` and string
   intrinsics, typed arrays, collection methods.
2. **Less on the tree-walker**: functions that run `eval` of text made at run time, and the arrows and
   methods of such scripts.
3. **Benchmarks per step.** v8-v7 (`scripts/run-v8bench.sh`), Octane, ARES-6 and `cargo bench -p
   lumen-js --bench engine`, paired before/after runs on the same machine; no step may make JS
   slower.
4. **Typed tier code generation** from the TypeScript / JSDoc facts ([typed-tier.md](typed-tier.md))
   on top of the shared JIT.
5. Remaining items of the JS performance work against node:
   [performance-roadmap.md](performance-roadmap.md) (a snapshot).
6. **Node compatibility.** Known failures of Node's own tests: `EventTarget` and `URLSearchParams`
   methods check for missing arguments before they check their receiver
   (`test-eventtarget*`, `test-whatwg-url-custom-searchparams-*`), `test-perf-hooks-*`,
   `test-stream-consumers`, `test-v8-flags`, memory tests that take too long (`test-gc-*`,
   `test-v8-serialize-leak`), and `test-tls-zero-clear-in`, which times out.
   `--disallow-code-generation-from-strings` has no effect yet.
7. **WebAssembly exceptions**: `WebAssembly.Tag` and `WebAssembly.Exception`, the two interfaces of the
   WinterTC Minimum Common API that are missing.

## Luau

- A type checker and builtin type definitions, which the `types` conformance script compares the
  globals against (currently `fail`). Upstream's native codegen scripts (`native*`) stay skipped
  while the shared JIT is the native tier.

## Python

1. **Python 3.14** (Home Assistant and Hermes need it).
   - Language: PEP 667 `frame.f_locals` as a write-through proxy, PEP 696 type parameter defaults. The
     `ast` module is still the 3.12 shape.
   - Natives: `_zstd` (`compression.zstd`, on `lumen-common` `compress`), `_interpreters` and
     queues (on the sub-interpreters and `lumen_os::channel::Queue`), `_hmac`, 3.14 changes to
     `_hashlib` / `_ssl` / `_socket`, Unicode 16.0 UCD, `_ast` for 3.14, native `OrderedDict`.
   - Rerun the CPython suite against 3.14 and write a new baseline
     (`crates/cpython-test-runner`).
2. **Platforms.** Linux: `import ssl` (`_ssl.HAS_PSK`) and `import zoneinfo` (the build data of
   `sysconfig`). Windows: `_socket` and `_ssl`, which `asyncio` and `multiprocessing` need.
3. **CPython suite failures**: by cluster; timeouts under parallel load, `test_bz2` and
   `test_resource` crashes, `test_hash` flakiness, ftplib/poplib TLS hangs.
4. **Real-world programs**: Home Assistant, Hermes plugins, OpenClaw, LLM SDKs (openai,
   anthropic, httpx, pydantic).
5. `dir_fd` is emulated through the directory path (racy); real `*at` calls are needed.
6. Output of subinterpreters should go where the output of the interpreter that started them goes.

## GDScript and Pascal Script

- GDScript: unboxed value types (`Vector2`, `Color`, ...) that the JIT can keep in registers, cheaper
  checks of typed parameters, the analyzer errors and warnings that Godot's scripts still expect, and
  an adapter for the debugger.
- Pascal Script: files, streams and the objects of string lists in programs compiled ahead of time.
- A heap limit for both, as the other languages have.

## Cross-cutting

- OS-native TLS (Network.framework / SChannel) with OpenSSL and rustls fallbacks; `lumen-tls`
  then uses `lumen_common::pem` and drops its second OpenSSL binding table.
- Hand-written code to replace with maintained crates: `sha-crypt`, `httparse`, `wasmparser`,
  Bun hashes (`xxhash` / `wyhash` / `rapidhash`), `unicode-normalization` for JS. xz stays
  hand-written by choice.
- A shared line editor for Python `readline` / `_pyrepl` / `_curses` and the Node REPL.
- Keep `lumen-common` free of OS calls so it can become `no_std + alloc`.
- Known issues: `bun_postgres` SCRAM test hangs on macOS; 70 `lumen-runtime` tests need a large
  stack in debug builds (`RUST_MIN_STACK=16777216`).
- A traced, generational heap (see the heap decision in [lumen-vm.md](lumen-vm.md)) is a possible
  later step and must keep a deterministic-death mode for Python.
