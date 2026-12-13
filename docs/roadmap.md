# Roadmap

What is left, by language and for the shared core. Finished work is not listed; the commit log
and [lumen-vm.md](lumen-vm.md) record it. The rule behind the ordering: no language may get
slower, so a language moves onto a shared piece only when its benchmarks are on par with its
previous implementation.

## Shared core and JavaScript

1. **JS on the shared loop.** The JS-specific loop's JIT and native AOT tier are deleted; compiled
   JS runs on the shared loop and JIT (see [languages/js.md](languages/js.md)). Open items:
   - generators, async functions and derived constructors on the shared coroutine support (they
     run on the JS stack VM, `bytecode::drive_vm`, which goes once nothing needs it);
   - the shared-JIT rows marked "no" or "partial" in [lumen-vm.md](lumen-vm.md#mechanisms-of-the-deleted-js-jit-shared-jit-status)
     (calls not run in place, general inlining, `Math` and string intrinsics, typed arrays,
     collection methods).
2. **Benchmarks per step.** v8-v7 (`scripts/run-v8bench.sh`), Octane, ARES-6 and `cargo bench -p
   lumen --bench engine`, paired before/after runs on the same machine; no step may make JS
   slower. The JS-only JIT design docs ([jit.md](jit.md), [jit-optimizations.md](jit-optimizations.md),
   the `jit-notes/`) describe the deleted JS JIT; what still applies moves into the `lumen-vm`
   documentation.
3. **Rename `crates/lumen-js` to `crates/lumen-js`**, with the package, binary and path updates that
   follow (`lumen-cli` keeps the runtime entry point). Planned; not started.
4. **Typed tier code generation** from the TypeScript / JSDoc facts ([typed-tier.md](typed-tier.md))
   on top of the shared JIT.
5. Remaining items of the JS performance work against node:
   [performance-roadmap.md](performance-roadmap.md) (a snapshot).

## Luau

- **Debugger hooks** in the `lumen-vm` loop, at no cost when disabled: line breakpoints (patch an
  instruction and re-execute the original), a per-instruction single-step hook, local and
  argument inspection over live frames (register to local-name debug info), and a `lua_break`
  that suspends a running thread. This is what the upstream `debugger` conformance script needs
  (currently `fail`).
- A type checker and builtin type definitions, which the `types` conformance script compares the
  globals against (currently `fail`). Upstream's native codegen scripts (`native*`) stay skipped
  while the shared JIT is the native tier.

## Python

1. **Python 3.14** (Home Assistant and Hermes need it).
   - Language, first t-strings (PEP 750, `string.templatelib`), which unblocks `annotationlib`,
     `typing`, `dataclasses`, `asyncio` and 12 of the 13 corpus scripts in `expected-failures.txt`;
     then PEP 649/749 deferred annotations (`__annotate__`), PEP 667 `locals()` /
     `FrameLocalsProxy`, PEP 696 type parameter defaults. The `ast` module is still the 3.12
     shape.
   - Natives: `_zstd` (`compression.zstd`, on `lumen-common` `compress`), `_interpreters` and
     queues (on the sub-interpreters and `lumen_os::channel::Queue`), `_hmac`, 3.14 changes to
     `_hashlib` / `_ssl` / `_socket`, Unicode 16.0 UCD, `_ast` for 3.14, native `OrderedDict`.
   - Rerun the CPython suite against 3.14 and write a new baseline
     (`crates/cpython-test-runner`).
2. **Python on the shared bytecode and JIT** (the shared loop is the only Python loop; the JIT is still opt-in): compile to `lumen_vm::bytecode` with Python
   extension ops (`__add__` dispatch, `with`, comprehension helpers), implement `Lang` and
   `JitSpec` / `TableSpec` for Python, behind the same gate (corpus timings on par or better).
3. **CPython suite failures**: by cluster; timeouts under parallel load, `test_bz2` and
   `test_resource` crashes, `test_hash` flakiness, ftplib/poplib TLS hangs.
4. **Real-world programs**: Home Assistant, Hermes plugins, OpenClaw, LLM SDKs (openai,
   anthropic, httpx, pydantic).
5. `dir_fd` is emulated through the directory path (racy); real `*at` calls are needed.

## Cross-cutting

- OS-native TLS (Network.framework / SChannel) with OpenSSL and rustls fallbacks; `lumen-tls`
  then uses `lumen_common::pem` and drops its second OpenSSL binding table.
- Hand-written code to replace with maintained crates: `sha-crypt`, `httparse`, `wasmparser`,
  Bun hashes (`xxhash` / `wyhash` / `rapidhash`), `unicode-normalization` for JS. xz stays
  hand-written by choice.
- A shared line editor for Python `readline` / `_pyrepl` / `_curses` and the Node REPL.
- Keep `lumen-common` free of OS calls so it can become `no_std + alloc`.
- Known issues: `bun_postgres` SCRAM test hangs on macOS; 70 `lumen-runtime` tests need a large
  stack in debug builds; `test-tls-zero-clear-in` times out.
- A traced, generational heap (see the heap decision in [lumen-vm.md](lumen-vm.md)) is a possible
  later step and must keep a deterministic-death mode for Python.
