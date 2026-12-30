# JavaScript and TypeScript (`crates/lumen-js`)

A from-scratch ECMAScript engine, plus a runtime on top (event loop, Node and Web APIs).

## Front end

- `lexer.rs`, `parser.rs`: the full language, including ES modules (top-level await,
  `import defer`, source phase), and TypeScript syntax (types are stripped with positions
  preserved).
- JS compiles through Lumen IR (`ir/`, see [../lumen-ir.md](../lumen-ir.md)): scripts, modules
  and the functions that tier up. `bytecode.rs` keeps the `Chunk` of such a function (frame layout,
  name caches, call-site positions). A function that Lumen IR cannot write (an arrow or a method
  called outside a program that IR ran, a body the IR does not cover) stays on the tree-walker.
- `typescript/` (feature `typed`): the TypeScript / JSDoc analysis behind `lumen-cli typed`.
  This is the front-end half of the design in [../typed-tier.md](../typed-tier.md); code
  generation from the facts is not implemented.

## Runtime

Language surface: generators and `async`/`await` (stackful coroutines; async bodies suspend on
the bytecode VM itself), full `RegExp` (including `\p{...}` and inline modifiers), typed arrays,
`Proxy`/`Reflect`, `Intl` (feature `intl`, ECMA-402 with CLDR tables, the largest contributor to
binary size), and `Temporal`.

Execution tiers:

- **Tree-walking interpreter** (`interpreter.rs`, `eval.rs`): the reference oracle. The spec
  semantics live here and the other tier must match it observably (`lumen-difftest` checks this).
- **Bytecode VM** (default): functions compile whole or not at all, with no deoptimization of the
  bytecode tier.
- **JIT** (feature `jit`, on `lumen-codegen`): hot functions and loops compile to native code
  (x86-64, AArch64, ARM Linux, and a WebAssembly module on wasm32). See
  [../lumen-vm.md](../lumen-vm.md).

Selection: `--tier=interp|bytecode` or `LUMEN_TIER=interp`. JIT switches: `LUMEN_NO_JIT`,
`LUMEN_VM_JIT=off|eager`, `LUMEN_TIER_LOG`, `LUMEN_VM_JIT_DUMP=<dir>`.

Other pieces: ahead-of-time compilation ([../aot.md](../aot.md), `lumen-aot`), the `embed` API
(native-function registration, host state, event-loop hooks, `JsHost` for `lumen-bind`), and the
runtime crates listed in the [README](../../README.md#the-javascript-runtime). Native Web and Node
pieces are described in `docs/native-*.md` ([index](../README.md)).

Embedding the engine from Rust: [../embedding.md](../embedding.md#javascript). Declaring natives:
[../bind.md](../bind.md).

## Use of lumen-vm and extensions

JS runs on these shared pieces: the heap and collector (`Gc<Object>` with
`GcPayload` in `value/gc_edges.rs` and `CollectHost` as `JsCollect` in `interpreter/collect.rs`),
the string core and shapes (`jstr.rs`, `lstr.rs`, `value/props/shapes.rs`), frame and tier
state, the register bytecode loop and the JIT (`lumen_vm::bytecode`, `exec::native`). It adds:
the object payload with inline property and element slots, JS scopes (`Env`), the JS encoding
layer on strings (UTF-8 plus UTF-16 index) and the Lumen IR front end of the shared loop.

## The shared loop

| | |
|---|---|
| Interpreter | `lumen_vm::bytecode` dispatch loop, register machine, `Lang` impl `JsLang` |
| JIT | the shared JIT of `lumen-vm`; JS layout emitters in `bytecode/shared/emit/` |
| JIT policy | `Engine::set_jit_mode`, `LUMEN_VM_JIT`, `LUMEN_NO_JIT` |
| Fallback | the tree-walker (`Interp`) for functions Lumen IR does not write |

Lumen IR writes each function as a `Proto<JsLang>` (`ir/bytecode.rs`, `ir/runtime.rs`); the
adapter is `bytecode/shared.rs`, `shared/translate.rs`, `shared/lang.rs`, `shared/ext.rs`. JS-specific
operations are extension ops (bitwise operators with inline 32-bit integer JIT support, loose
equality, `NEW_PREP`, and the IR runtime ops). A function either has an IR body or runs on the
tree-walker; `LUMEN_IR_LOG=declined` prints why IR declined one (`=1` also prints the IR) and `LUMEN_TIER_LOG=1` reports bails.
The register layout and the full design are in [../lumen-vm.md](../lumen-vm.md).

An image (`lumen-cli compile app.js`, either tier) holds syntax trees and no machine code: functions
compile when they run. Machine code ahead of time comes from the LLVM backend. See
[../aot.md](../aot.md) and [../llvm.md](../llvm.md). Remaining work on the shared JIT is listed in
[../lumen-vm.md](../lumen-vm.md#remaining-work).

## Standard library and runtime modules

ECMAScript built-ins are in the engine (`builtins/`). The runtime adds `console`, `process`,
timers, the WinterTC Minimum Common API (`lumen-web`: fetch with verified HTTPS through
`lumen-tls`, URL, streams, crypto, ...), `Lumen.serve`, `node:` modules (`lumen-node`: fs, path,
os, Buffer, worker_threads, sqlite, N-API addons, ...), ESM and CommonJS loaders, and a
browser build. Details and deferred items are in the [README](../../README.md#the-javascript-runtime)
and the checklists at the top of `crates/lumen-web/src/lib.rs` and `crates/lumen-node/src/lib.rs`.
What a program may reach (files, network, processes, native code) is the runtime's `Access`:
[security.md](../security.md).

## Saved states

`Engine::save_state` and `restore_state` ([embedding.md](../embedding.md#saving-the-state-of-a-runtime); `src/saved.rs`, with the
features `compiler` and `embed`) take the heap, the global scope, the ES modules that have run, the jobs that wait, and
suspended generators, async functions and async generators to another process. What scripts changed in built-in objects
is in a state too.

Call `Engine::name_host_objects` when the host has defined everything and no script has run yet, in both engines. After
loading, set the module loader and the import map again.

Saving fails, and says where, for:

- a second realm (`ShadowRealm`, `new_realm`) and `SharedArrayBuffer`,
- a generator or async function that only the tree walker can run, such as one that assigns to its own name in a direct `eval`,
- modules that wait in a top-level `await` or were imported without running (`import defer`, `import source`), and imports,
  engine timers and `Atomics.waitAsync` under way,
- functions of the host that have no name.

Not in a state: the timers and tasks of `lumen-runtime`, the old `RegExp.$1` properties, and the seed of `Math.random`. An
instance of a host class that is not `Stored` keeps the data that the new engine has under its name. Saving
compiles every function that was never called, so the first save of a big program takes longer.

The test262 runner checks this: `T262_SAVED=2` (feature `saved`) loads and saves the state after each test again, and
has async tests go on in another engine before each job.

## Memory

- Objects live on the shared heap. The cycle collector runs when enough was allocated, and when the
  event loop is about to wait after a lot of allocation.
- Cold function bodies are released and parsed again from their source when they are called next. The
  same holds for module initialization code once it has run. Closures, exports and source positions stay.
- When a worker or another realm ends, everything it owned is collected
  (`lumen_js::collect_disposed_realms`). The collector counts what call sites remember, so a site in
  another realm does not keep an ended one alive.
- Generators and `async` functions suspend on the bytecode loop. Those that only the tree-walker can
  run use an OS thread each; at most eight idle ones stay warm, for one second.
- `LUMEN_MEM_STATS=1` prints a memory breakdown at normal exit: process, allocator and a walk of the
  realm by category. Add `LUMEN_MEM_GC=1` to report at each collection too. Exact allocator counters
  need the Cargo feature `mem-stats`, and the walk costs time, so both are off by default.
- `--max-old-space-size=MB` limits the heap; a script that exceeds it gets a `RangeError`.

## Conformance

- test262: 53,574/53,574 (including annexB, intl402, staging), on the bytecode tier and with
  `LUMEN_TIER=interp`. One test is skipped (`annexB/.../block-decl-func-skip-arguments.js`, which
  contradicts two SpiderMonkey staging tests and V8).
- Run: `scripts/test262-clone.sh` once, then `scripts/run-test262.sh` (harness:
  `crates/test262-runner`); `LUMEN_VM_JIT=eager` runs the suite with eager JIT compilation.
- Tier agreement: `cargo run --release -p lumen-difftest -- --count 2000`.
- Node compatibility: `scripts/run-node-compat.sh` (`crates/node-compat-runner`).
  [../performance-roadmap.md](../performance-roadmap.md) carries a dated count; the figure
  changes often, so rerun the runner for a current one.

## Performance

Reference: Node (V8). The only recorded full comparison is
[../performance-roadmap.md](../performance-roadmap.md), taken at commit `d8d4e94` on 25 Sep 2026
(Ryzen 9 5950X, Windows 11, node v24.18.1, release build with the JIT): median 10.0x and geomean
8.9x of node's time over 127 micro-benchmarks, with wins on exception-heavy and backtracking-regex
cases and large gaps on numeric kernels and allocation. That snapshot is old; use
`scripts/bench-compare.sh` (v8-v7 on node, bun and lumen) and the scripts under `scripts/run-*.sh`
for current numbers.

## Known gaps

- Calls that are not run in place cost more than they did under the deleted JS JIT (see
  [../lumen-vm.md](../lumen-vm.md#remaining-work)).
- Bodies with a direct `eval` in them, and arrows and methods of scripts that contain one, stay on the
  tree-walker. In the browser the asynchronous ones and the generators among them throw (see
  [../browser-runtime.md](../browser-runtime.md#today)).
- The typed tier does not yet generate code from type facts.
- Per-area deferred items (N-API surface, `fs.glob` options, package `imports` patterns) are listed in
  the README's runtime section.
- `--disallow-code-generation-from-strings` is accepted and has no effect.
- WebAssembly: no tables of `exnref`, no `(ref exn)` types and no `compileStreaming`
  ([../native-wasm.md](../native-wasm.md)).

## CLI

[security.md](../security.md) says how to restrict what a program reaches, with `--permission` or when
embedding.

- `lumen-cli` (crate `lumen-cli`): the CLI for every Lumen language; JS is the default for the
  REPL, `-e` and stdin, and any `.js .mjs .cjs .ts .mts .cts .jsx .tsx` script (or `--lang js`,
  or a `node` shebang). REPL, `file.js [args]`, `-e 'code'`, `-p`, stdin (`-`), the `typed`
  analysis subcommand and the packaging entry points of `lumen-aot` (JS-only). See the README's
  "One CLI for every language". Many of Node's options work; `lumen-cli --help` lists the common ones.
- `lumen` (crate `lumen-js`, `src/bin/lumen.rs`): the minimal shell used as the test262 host;
  `lumen [--module] [--tier=interp|bytecode|jit] [--tier-threshold=N] [file.js ...]`,
  `-h` for all flags and environment variables.
