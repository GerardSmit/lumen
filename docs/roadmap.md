# Roadmap

What is left, by language and for the shared core. Finished work is not listed; the commit log
and [lumen-vm.md](lumen-vm.md) record it. The rule behind the ordering: no language may get
slower, so a language moves onto a shared piece only when its benchmarks are on par with its
previous implementation.

## Shared core and JavaScript

1. **JS onto the shared loop** (feature `shared-loop`, `LUMEN_JS_LOOP=shared`; see
   [languages/js.md](languages/js.md)). Open items:
   - generators, async functions and derived constructors on the shared coroutine support;
   - direct calls: frame enter/leave hooks for `this`, activation environments, `arguments`,
     `new.target`, so the shared JIT's direct native-to-native calls apply (today every JS call
     round-trips through `Interp::call`; v8-v7 was about 2.8x slower than the legacy loop at the
     last measurement);
   - operand-stack values kept in their source registers, and inline JIT paths for field access
     (JS's own element-access JIT can move onto `TableSpec`);
   - JIT safepoints, so native loops poll the collector.
2. **The paired v8-v7 gate.** Run the legacy and shared loops back to back on the same machine
   (v8-v7 via `scripts/run-v8bench.sh`, plus Octane, ARES-6 and `cargo bench -p lumen --bench
   engine`), against the baseline recorded at commit `54992c94`. The shared loop becomes the default
   only when every benchmark is on par or better; each step records before and after numbers.
3. **Delete the legacy JS loop and JIT** once the gate passes: the stack-VM dispatch
   (`bytecode::drive_vm`, `run_vm_frames`, inline frames), `bytecode/jit/*`, `jit_ir`, and the
   feedback paths only they read. The compiler and `Chunk` stay as the front end. The JS-only JIT
   design docs ([jit.md](jit.md), [jit-optimizations.md](jit-optimizations.md), the
   `jit-notes/`) are then folded into `lumen-vm` documentation or removed.
4. **Rename `crates/lumen` to `crates/lumen-js`**, with the package, binary and path updates that
   follow (`lumen-cli` keeps the runtime entry point). Planned; not started.
5. **Typed tier code generation** from the TypeScript / JSDoc facts ([typed-tier.md](typed-tier.md))
   on top of the shared JIT, once JS runs on it.
6. Remaining items of the JS performance work against node:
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
