# Working on Lumen

These rules apply across the workspace, including examples, build scripts
and work delegated to other agents.

## Cargo features

- Make every optional capability selectable through additive Cargo features.
  Keep the core minimal and preserve the existing default user experience.
  Document necessary dependencies between features.
- Gate the whole capability with Rust `#[cfg]` and Cargo features. Include
  imports, public APIs, registration, generated code, build dependencies,
  binaries, examples and tests. Use `required-features` where appropriate.
- Use optional dependencies, `dep:crate`, `default-features = false` and weak
  forwarding such as `crate?/feature` to avoid enabling unrelated components.
  Check all paths that can re-enable a dependency through feature unification.
  A runtime switch alone cannot remove build work.
- Each CLI language must work without unrelated frontends or host extensions.
  CIL alone must exclude JS, Node, browser, HTML and font dependencies.
  Numeric AOT must work without an allocator. Managed AOT must reuse the VM
  heap and GC without requiring the interpreter, JIT, OS or compiler on target.
- Document supported combinations and cover them in isolated CI jobs.
  Inspect resolved features and linked outputs as well as behavior. A full
  workspace build can hide missing gates.

## One implementation per behavior

- Search existing crates before adding a helper, algorithm or generated
  artifact. Reuse or extract one implementation at the lowest appropriate
  shared layer. Migrate callers and remove obsolete copies in the same change.
- Keep wrappers thin. Express language semantics, ABI differences and platform
  policy through data, traits or adapters. Share common mechanisms and retain
  distinct behavior where the language or target requires it.
- Use features for selectable services. Keep independent crate boundaries for
  distinct build products, procedural macros and genuine dependency boundaries.
  Do not fork the VM for a different build profile.
- Lumen owns compiler and runtime mechanisms. Ember owns game services and
  shipping. Console examples are test fixtures only. See the
  [portable runtime plan](docs/portable-runtime.md#ownership).

## General-purpose standalone AOT

- Follow the [cross-language AOT plan](docs/portable-runtime.md#general-purpose-standalone-aot).
  Fix the underlying operation for all applicable frontends. Never key
  compiler behavior to a fixture, expected result or incidental code shape.
- Base specializations on language semantics, ABI requirements or proven
  optimizations. Preserve exact framework binding checks. Remove redundant
  narrow paths as the general implementation lands.
- Keep original programs intact. Add independent variations and composition
  cases, and report restrictions separately from passing examples. Never
  count interpreter fallback as standalone AOT.

## Batch implementation before validation

- Respect any explicit build or test hold. During a hold, use source review,
  existing reports and diff inspection. Do not start background validation.
- Complete multiple related changes and write their regression cases before
  compiling or testing. Integrate worker edits and review the combined diff.
  Do not run `cargo check`, builds, Clippy, tests or benchmarks after each edit.
- Assign one validation owner. Workers return edits and notes without launching
  checks. Coordinate across active chats so only one heavy command runs on
  this PC at a time. Use at most two build jobs and one test thread by default.
- Keep coordination silent when Cargo already serializes the work. Its build
  lock does not cover separate output directories, profiles or running tests.
  For independent jobs such as Windows and WSL, keep the current owner until
  the batch finishes. If another chat is waiting, send only `Build slot free`
  to that chat. If a handoff is already arranged, do not request it again.
  Otherwise a waiting chat may ask once with `Queue me next`. No routine
  acknowledgements, estimates, progress messages, polling or snapshot updates.
  Raise a real blocker or conflicting edit directly when needed.
- Once validation is allowed, run the smallest relevant checks together once
  per substantial batch. Reuse artifacts and results. Group fixes from one
  failure report before rerunning affected checks. Reserve workspace builds,
  large upstream suites, emulator matrices and benchmarks for integration
  milestones or explicit requests.
- Report the exact scope checked and anything deferred. Never report unrun
  checks as passing.
