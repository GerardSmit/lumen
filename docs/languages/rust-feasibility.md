# Rust on Lumen: feasibility of a compile → run path without rustc's build

Can Lumen run a Rust application like Ember straight from source, so an
edit runs in about a second instead of a multi-minute `cargo build`, several agents can work on the
same code base without blocking each other on cargo's build lock, no PDBs or executables pile up,
and a crash still names the file and line?

Short answer: **the compile side is feasible and measured; the run side is the real project.**
rust-analyzer's front end (as the maintained `ra_ap_*` crates) re-checks Ember after a one-line
edit in 0.1–1.5 s where cargo needs 7–34 s, and lowers 99.6 % of Ember's function bodies to MIR.
What does not exist yet is the part of Lumen that runs that MIR: a flat-memory execution model,
Rust's intrinsics and `std`, and calls into native dependencies. Those are new to Lumen and
decide whether the whole thing works.

| Goal | Feasible? | Evidence |
|---|---|---|
| Edit → checked code in ~1 s | **Yes, measured** | `ember-core` body edit: 0.23 s to re-check (`cargo check`: 12–13.5 s, `cargo build`: 31–34 s; rust-analyzer does not run the borrow checker, see §2). Leaf edit: 0.09 s (cargo: 7.4 s). Interface edit: 1.5 s |
| Daemon start | **Yes, measured** | 8.9 s to load and resolve all 441 crates on 12 threads; inference then happens per function on demand |
| Edit → running code | **Not yet, unproven** | Needs Lumen's Rust executor (does not exist). rust-analyzer's own interpreter passes 2 of 280 `ember-core` tests; the failures are missing derive bodies, atomics and intrinsics, i.e. the work Lumen would do |
| Agents not blocking each other | **Yes, by design** | One daemon, one in-memory overlay per worktree; no cargo build lock for workspace code. Memory: ≈ 10.6 GB for one fully checked Ember, 4.7 GB after priming; sharing dependencies between worktrees is unmeasured |
| No PDB / exe pile-up (15 GB in Ember's `target/debug` today) | **Yes, for workspace code** | Nothing is written for code Lumen runs; native dependencies are built once and shared |
| Crash still names file and line | **Yes, existing infrastructure** | Lumen's `(pc, line)` tables, one debugger core, `lumen-dap`; filled from MIR spans instead of a PDB |
| Runtime speed good enough for Ember | **Unknown** | Not measurable before a prototype; mixed mode keeps wgpu/winit/C libraries native |

All numbers below were measured on 2026-12-14 on the development machine (Ryzen 9 5900X, 12 cores,
64 GB RAM, Windows 11), Rust 1.98.0, `rust-analyzer` 1.98.0 and `ra_ap_*` 0.0.370, global cargo
config `jobs = 6`, `incremental = false`.

## 1. Where the time goes today (cargo, measured)

Ember: 985 k lines in the workspace (rust-analyzer's count, `third_party` included), 8.1 M lines of
dependencies, 441 crates. Debug profile, warm cache, one-line function-body edits.

| Edit | cargo build | Breakdown |
|---|---|---|
| no-op | 0.76 s | fingerprinting |
| body of `stats::write_json` (leaf crate `ember`) | 7.4 s / 7.2 s | cargo 0.6 s, `ember` front end 1.7–2.0 s, codegen 0.7 s, bin 4.2 s of which `run_linker` 3.6 s |
| body of `DebugName::clear` (`ember-core`, 14 dependents) | 34.1 s / 31.1 s | every dependent recompiled from scratch: Σ front end ≈ 34 s, Σ codegen ≈ 33 s (6 jobs); critical path ≈ 18 s of front ends, then the bin |
| same edit, `cargo check -p ember --bin ember` | 13.5 s / 12.0 s | no codegen, no link; the 14 dependents are still re-checked (no-op check 0.87 s) |

- **Cargo has no early cutoff.** A body-only edit in `ember-core` changes no interface, yet all 14
  dependent crates are type-checked and code-generated again. That is most of the 31 s.
- **Linking is the leaf-edit cost.** 3.6 s of the bin's 4.0 s is `run_linker` for a 95 MB exe.
  `rust-lld` was no faster (3.7 s). Without a PDB (`/DEBUG:NONE`) the link still takes 3.0 s, so the
  PDB costs ~0.6 s; the rest is the volume of unoptimised object code.
- **PDBs:** 403 files, 15 GB in Ember's `target/debug` alone (`ember.pdb` 369 MB, present 4×:
  uplifted, `deps/`, two older hashes). rustc on MSVC passes `/DEBUG` even at `debuginfo=0`.
- **Agents:** cargo takes an exclusive lock on the target directory, so agents sharing one wait for
  each other; agents in separate worktrees each rebuild everything and keep their own ~20–30 GB.

## 2. The compile side with rust-analyzer (measured)

### Cold analysis

`rust-analyzer analysis-stats` on Ember, single-threaded (`--parallel` panics in this version with
36 k × "Try to use attached db, but not db is attached", a rust-analyzer bug):

| Phase | Time | Memory delta |
|---|---|---|
| Load workspace (cargo metadata, build scripts, proc macros) | 3.7 s | 431 MB |
| Item trees | 37.2 s | 3.2 GB |
| Item collection (name resolution, all 441 crates) | 27.9 s | 2.2 GB |
| Expression store lowering | 26.5 s | 1.8 GB |
| Type inference (workspace bodies) | 142.0 s | 2.0 GB |
| MIR lowering | 11.6 s | 1.5 GB |
| Const evaluation | 14.7 s | 0.3 GB |
| **Total** | **261.6 s** | **≈ 10.6 GB** |

- 69,576 bodies, 4.13 M expressions. Unknown types: 2,525 expressions (0.06 %), 6 type mismatches.
- MIR lowering failed for 779 bodies (1 %); const evaluation failed for 30 % of consts.
- Parallel cold start (`prime-caches`, 12 threads: load, item trees, name resolution for all 441
  crates): **8.9 s** (1.5 s load + 7.3 s priming), 4.7 GB. After that, inference is on demand per
  function, so a daemon that translates lazily is ready in ~9 s; the 262 s above is the cost of
  checking every body up front, which an edit loop never needs.

### Edit loop

`ra_edit` (a 300-line harness on `ra_ap_load-cargo`, `ra_ap_hir`, `ra_ap_ide`;
`scripts/rust-feasibility/ra_edit`) loads Ember with build scripts and proc macros, type-checks and MIR-lowers every workspace
body, then applies the same edits as the cargo test to rust-analyzer's in-memory copy (nothing on
disk changes) and measures again. 57,502 bodies, 2.50 M expressions.

| Step | Time |
|---|---|
| Cold: load 3.0 s + name resolution 21.3 s + inference 46.8 s + MIR 6.9 s | **≈ 78 s** (single thread) |
| Warm, no edit, re-validate all bodies | 0.03 s |

| Edit | Apply + re-resolve | Re-check edited fn (infer + MIR) | Re-validate all 57 k bodies | cargo |
|---|---|---|---|---|
| `ember-core` body (`DebugName::clear`) | 0.13 + 0.10 s | < 1 ms | 0.53 s | build 31–34 s, check 12–13.5 s |
| `ember` leaf body (`stats::write_json`) | 0.00 + 0.07 s | 18 ms | 0.51 s | 7.4 s |
| `ember-core` interface (new `pub fn`) | 0.01 + 0.31 s | — | 1.20 s | ~31 s |

Salsa's dependency tracking is the early cutoff cargo lacks: after a body edit only that body is
recomputed; after an interface edit the dependent name resolution is redone, but bodies whose
inputs did not change are revalidated, not re-inferred.

The work is not identical to `cargo check`: rust-analyzer runs name resolution, type inference
and MIR lowering, but not the borrow checker, lints or const evaluation of everything (30 % of
consts fail to evaluate). rustc stays the final gate. The fair comparison for the `ember-core`
edit is 0.23–0.53 s against `cargo check`'s 12–13.5 s; most of the gap is early cutoff.

### What rust-analyzer cannot lower

| Count | Kind | Meaning |
|---|---|---|
| 1,764 | `TraitFunctionDefinition` | trait method without a default body; nothing to lower, not a failure |
| 163 | `IncompleteExpr` | expressions the lowering does not model (seen in FFI code) |
| 45 | `NotSupported("k#offset_of")` | `core::mem::offset_of!` |
| 11 | other | inaccessible locals, unresolved `linkargs`, error bodies |

So ~220 real bodies (≈ 0.4 %) need either a fix in rust-analyzer or a fallback to native code.

### Semantic fidelity: rust-analyzer's own MIR interpreter

`rust-analyzer run-tests` runs a project's unit tests through rust-analyzer's MIR interpreter, with
no rustc codegen at all — an existing compile → run path. The shipped command panics on the first
test in this version (the same "db not attached" bug as `--parallel`), so `ra_edit --tests
ember_core` runs the same interpreter (`hir::Function::eval`) with the database attached, over
`ember-core`'s 280 unit tests (`cfg(test)` on):

| Tests | Result |
|---|---|
| 2 | pass |
| 207 | fail: `NotSupported("evaluating builtin derive impls is not supported")`: `#[derive(Clone, PartialEq, Debug, …)]` impls have no body in rust-analyzer |
| 22 | fail: MIR lowering of `atomic_add` failed |
| 41 | fail: intrinsics not implemented: `minimum_number_nsz` / `maximum_number_nsz` (float min/max), `write_box_via_move`, `compare_bytes`, external `hypotf` |
| 7 | fail: `UndefinedBehavior`: `unreachable` executed (4), out-of-bounds write (3) |

Total 3.7 s after a 3.0 s load. `cargo test -p ember-core --lib` after the same body edit: 5.55 s
(4.33 s build, 1.07 s run), 278 passed, 2 ignored.

What this says:

- rust-analyzer's front end is not the blocker; its interpreter is incomplete. Every failure class
  is a piece Lumen would implement anyway: bodies for built-in derives (generated from the
  definition, as rustc's expansion does), atomics, float and memory intrinsics, and native calls
  such as `hypotf`.
- Built-in derives are the largest single item and also a front-end item: rust-analyzer resolves
  `#[derive]` impls without producing bodies, so Lumen must synthesise MIR for `Clone`, `Copy`,
  `PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`, `Debug`, `Default`.
- The 7 undefined-behaviour reports are either interpreter bugs or real divergences between
  rust-analyzer's and rustc's semantics. They have to be diagnosed before trusting results.
- For unit tests inside one crate cargo is already fast (5.5 s); the large wins are the
  application run (7–34 s plus link) and edits in crates with many dependents.

## 3. What Lumen already has for this

| Need | In Lumen today |
|---|---|
| Source positions without PDBs | Every prototype carries `(pc, line)` and a name (`Proto::lines`, `Proto::line_at`); one debugger core does breakpoints, stepping, variables, tracing (`bytecode::debug`); `lumen-dap` speaks DAP to VS Code and others. A Rust front end fills these from MIR spans; panics, backtraces and `#[track_caller]` locations come from the same table. Nothing is written to disk. |
| Pointers as addresses | C# (`lumen-cil`) represents managed, `ref` and unmanaged pointers as raw addresses (`Value::Ptr`) with address arithmetic (`ldflda`, `ldind`/`stind`, `Unsafe`). |
| Calling native code | `lumen-cil/src/pinvoke/`: native calls, callbacks into managed code, C-ABI struct classification on x86-64 and AArch64. |
| Flat linear memory + native code generation | The WebAssembly engine (`lumen-web/src/wasm/`, ~8 k lines) translates a flat-memory ISA to `lumen-codegen` IR. |
| Lazy translation of typed IR | `lumen-cil` translates IL per method on first call into the shared register bytecode, with exact types for the JIT. |
| Interrupts, `--timeout`, safepoints | Shared VM, every language. |

Missing: a value model for Rust's flat memory (structs by value, enums with niches, slices,
`dyn` vtables), Rust's intrinsics and lang items, `std` running on Lumen, and the bridge to native
Rust code with rustc's (unstable but fixed-per-version) ABI.

## 4. Design that the measurements support

```
            edit (any agent, any worktree)
                     │  file change, in memory
                     ▼
   ┌──────────── lumen-rs daemon (one per machine) ─────────────┐
   │ ra_ap_* database: sysroot + crates.io deps loaded once,      │
   │ one overlay per worktree                                     │
   │   infer + MIR for changed bodies only (salsa early cutoff)   │
   │   MIR → Lumen bytecode, per function, on first call          │
   │   (pc, line) tables from spans → panics, backtraces, DAP     │
   └──────────────────────────────┬──────────────────────────────┘
                                  │ swap changed functions
                                  ▼
   running program: workspace crates on Lumen (interpreter → JIT)
                    native deps (wgpu, winit, C libs) built once by cargo
```

1. **Front end: `ra_ap_*`, not a new Rust parser.** Measured above. Pin one version; the API churns
   weekly (0.0.370 needs `hir::attach_db` around every query, which older versions did not).
2. **One daemon, many worktrees.** Agents talk to one process; each worktree is an overlay of the
   workspace crates on top of a shared sysroot and dependency graph. No cargo lock is taken for
   workspace code. Memory: a single Ember instance is ≈ 10.6 GB, most of it the 8.1 M lines of
   dependencies, which the overlays share; the per-worktree increment still has to be measured.
3. **Execution: MIR → Lumen, lazily.** Only functions that run are translated (MIR lowering costs
   ≈ 0.12 ms per body; a single edited function is far below that). Flat memory with rustc's
   layouts: rust-analyzer computes layouts with rustc's own layout crate (`ra_ap_rustc_abi`); only
   1 of Ember's layouts failed.
4. **Mixed mode is required for Ember.** wgpu, winit, audio and C libraries stay native, built once
   by cargo into a shared directory (crates.io paths are identical across worktrees, unlike
   workspace crates). Generic dependency code instantiated with workspace types (`Vec<Node>`,
   iterators) runs on Lumen from the dependency's MIR.
5. **rustc stays the gate.** rust-analyzer does no borrow checking and lacks some of rustc's errors.
   Lumen is the inner loop; `cargo build` / CI still has to pass before a merge.

## 5. Risks, in order

1. **Native interop (unknown, highest).** Calling native Rust from Lumen and back needs rustc's
   Rust ABI for that compiler version and identical layouts, plus `dyn` vtables and panics crossing
   the boundary. The C# P/Invoke work covers the C ABI only.
2. **Runtime speed (unknown).** Unoptimised MIR on Lumen's interpreter and JIT, against a native
   debug build. A game loop has to stay interactive. Not measured; needs the prototype.
3. **`std`, intrinsics and derives (large, known, measured on `ember-core`).** `std` is Rust over
   intrinsics and OS calls; each intrinsic needs a Lumen implementation, OS calls go through
   `lumen-os` or native. 268 of 278 interpreter failures on `ember-core`'s tests are missing
   derive bodies, atomics and intrinsics.
4. **Front-end gaps (small, measured).** ≈ 0.4 % of bodies do not lower; 30 % of consts do not
   evaluate (values can come from rustc's metadata instead). Fallback: native code from the last
   cargo build.
5. **Semantic drift (partly measured).** rust-analyzer's inference is a different implementation
   from rustc's; a rare method-resolution difference becomes a runtime difference. 7 of 280
   `ember-core` tests report undefined behaviour in rust-analyzer's interpreter; until those are
   explained, drift cannot be ruled out.
6. **Memory per daemon.** ≈ 10.6 GB for Ember; 64 GB fits several worktrees only if dependencies are
   shared.

## 6. Phases

Each phase ends in a gate measured on Ember; stop if it fails.

| Phase | Builds | Gate |
|---|---|---|
| P0 | `crates/lumen-rs`: daemon on `ra_ap_*`, MIR → bytecode for safe code without FFI, flat memory, synthesised bodies for built-in derives, the atomics and intrinsics `ember-core` needs | the 278 `ember-core` unit tests that pass under cargo pass on Lumen; edit → test < 1 s (cargo: 5.5 s) |
| P1 | `alloc` + `std` on Lumen (collections, fmt, panics with Lumen backtraces), `lumen-dap` breakpoints in `.rs` files | all workspace unit tests that do not call native libraries pass |
| P2 | Native mixed mode: deps built once, Rust-ABI bridge, callbacks, panics across the boundary | Ember runs headless; frame time measured against a debug build |
| P3 | Hot swap into the running process, one daemon serving several worktrees | Ember windowed with live edits; memory per extra worktree measured |

Shared-code rules: the flat-memory backend is shared with the WebAssembly engine (move it out of
`lumen-web` into a shared crate first); Rust's own contracts (its ABI, intrinsics, panic protocol)
stay in `lumen-rs`.

## 7. Cheaper options checked

- **Dioxus `subsecond` (hot-patching).** Only patches the crate that holds `main.rs`; changes in
  library crates are ignored, and a `main.rs` that calls into `lib.rs` (Ember's layout) does not
  patch sensibly. Does not cover `ember-core` edits.
- **`rust-lld`.** No faster than `link.exe` here (3.7 s vs 3.6 s).
- **Cranelift backend.** Removes LLVM time only; the 31 s case is dominated by front ends cargo
  reruns, which it does not touch.
- **Dynamic linking of the big crates / `debug = false` for dependencies.** Should cut the 3.6 s link
  and the PDB volume; not measured. Neither fixes the missing early cutoff.

## Appendix: reproducing

- Cargo timings: `cargo build -p ember --bin ember --timings` after a body edit; the link time from
  re-running cargo's rustc command for the bin with `RUSTC_BOOTSTRAP=1 -Z time-passes`.
- From the Ember checkout, run `rust-analyzer analysis-stats .` (without `--parallel`).
- The edit harness: `scripts/rust-feasibility/ra_edit` (standalone crate; `ra_ap_load-cargo`,
  `ra_ap_hir`, `ra_ap_ide`, `ra_ap_ide_db`, `ra_ap_project_model`, `ra_ap_vfs`, `ra_ap_paths`, all
  `=0.0.370`). `ra_edit <workspace>` runs the edit loop, `ra_edit <workspace> --tests <crate>` runs
  that crate's unit tests through rust-analyzer's MIR interpreter. It loads the
  workspace with `load_workspace_at` (build scripts and the sysroot proc-macro server on), collects
  every local `DefWithBody` (module items, impl items, trait items), runs `expression_types` and
  `run_mir_body` inside `hir::attach_db`, then applies `ChangeWithProcMacros::change_file` edits
  through `AnalysisHost::apply_change` and repeats.
