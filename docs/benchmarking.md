# Comparing Lumen with other JavaScript engines

`scripts/bench-engines/` holds a small benchmark that runs the same program on Lumen (with and
without the JIT), QuickJS-ng and Node, and prints the best time of each test.

This is separate from `scripts/run-benches.sh` (Rust bench harness) and `scripts/run-v8bench.sh` /
`scripts/bench-compare.sh` (the V8 v7 suite). [js-benchmark.md](js-benchmark.md) runs the same
programs compiled ahead of time.

## Requirements

| Tool | Version used | Needed for |
|---|---|---|
| Rust | 1.98.0 | building Lumen |
| Python 3 | 3.12 | the runner |
| Node | 24.12.0 | the `node` column (optional) |
| QuickJS-ng | 0.18.0 (`6ec2310`) | the `qjs` column (optional) |
| CMake, Ninja, clang | | building QuickJS-ng |

The commands below are PowerShell, run from the Lumen repository root.

## 1. Build Lumen

```powershell
cargo build --release -p lumen-js --bin lumen
```

The program is `target\release\lumen.exe`. The `jit` feature is on by default.

Build `-p lumen-js --bin lumen`, not `-p lumen-cli`: the latter writes `lumen-cli.exe` and leaves
an older `lumen.exe` in place, which is then measured by mistake. Check the file's time before a
run.

A release build uses fat LTO and can take over 15 minutes. `--profile fast` builds much quicker
and is useful while working, but its numbers are lower; compare two builds only when both used the
same profile.

To measure a change, keep a copy of the earlier program first:

```powershell
Copy-Item target\release\lumen.exe target\lumen-old.exe
```

## 2. Build QuickJS-ng

```powershell
cmake -S path\to\quickjs -B path\to\qjs-build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=clang
```

```powershell
cmake --build path\to\qjs-build --target qjs_exe
```

## 3. Run

```powershell
python scripts\bench-engines\compare.py target\release\lumen.exe --old target\lumen-old.exe --qjs path\to\qjs-build\qjs.exe
```

| Option | Meaning |
|---|---|
| first argument | the Lumen program to measure |
| `--old` | an earlier Lumen program, adds the `old-*` columns |
| `--qjs` | the QuickJS program |
| `--node` | the Node program (default: `node` from `PATH`) |
| `--rounds` | how many times each engine runs (default 2), the best time counts |
| `--only` | run one test, for example `--only nbody` |

The `*-nojit` columns set the environment variable `LUMEN_NO_JIT=1`. Other `LUMEN_*` variables of
the shell are not passed on. An engine that exits with an error stops the run.

## What is measured

`bench.js` has 14 tests: `loop`, `calls` (recursive Fibonacci), `nbody`, `matrix`, `typedArray`
(sieve), `entities` (classes, inheritance, `super`), `alloc` (binary trees), `vectors` (`new` in a
loop), `closures` (`map`/`filter`/`reduce`), `sort` (with a comparator), `strings`, `map`, `json`
and `regexp`.

- Each test runs repeatedly for at least 1.5 seconds and at least 3 times. Short tests run several
  iterations per timing, because `Date.now()` has millisecond resolution.
- The printed time is the best one, in milliseconds per iteration. Lower is better.
- Every test returns a value, checked on every run. If engines disagree, or one engine's runs
  disagree (`first/other`), the line ends with `RESULT DIFFERS`.
- The `geomean` lines are the geometric mean of the per-test ratios.

These are microbenchmarks. They show where an engine is slow, not how fast a whole program will
be.

## Getting stable numbers

Close other heavy work, above all other builds and test runs. On a busy machine, single results
moved by 10 to 30 percent between runs. Run again before trusting a difference of that size.

## Profiling one test

Native profiles were taken with Linux `perf` under WSL, on a release build of the same commit:

```bash
cargo build --release -p lumen-js --bin lumen
printf 'var ONLY="nbody";\n' | cat - scripts/bench-engines/bench.js > /tmp/only.js
perf record -e cpu-clock:u -F 2000 -o /tmp/perf.data target/release/lumen /tmp/only.js
perf report -i /tmp/perf.data --no-children --percent-limit 0.6 --stdio
```

Set `LUMEN_NO_JIT=1` to profile the interpreter. With the JIT on, compiled code shows as
`[JIT]` addresses without names.

`LUMEN_VM_JIT_LOG=1` prints what the JIT compiles, inlines and gives up on.

On native JIT builds, set `LUMEN_VM_JIT_WORKERS=1` or `2` before the first
compilation to reduce concurrent compiler work on a small device. The
process-wide pool reads this value once. A positive integer lowers the
automatic worker count if smaller. Zero or an invalid value leaves it
unchanged. Fewer workers need fewer stacks and less scratch space but can
delay hot code. Measure startup, peak resident memory and warm time in
separate processes. Set a heap limit independently. The worker count
does not bound application memory or the code cache.

## Correctness checks

The benchmark only compares return values. Run the tests before trusting a speed change:

```powershell
cargo test --workspace --profile ci --exclude test262-runner --exclude node-compat-runner --no-fail-fast
```

`test262-runner` and `node-compat-runner` need their external test suites and are run with
`scripts/run-test262.sh` and `scripts/run-node-compat.sh`.

Tests of compiled code compare the result without the JIT against the result with it, see
`same_with_and_without_jit` in `crates/lumen-js/src/tests.rs`.

## Speed against Node, per kind of work

`categories.py` runs 32 small programs, one per kind of work (calls, closures, classes, absent fields, maps, text,
JSON, ...), with Node, the JIT and the ahead-of-time compiler. It prints how many times Node each one takes and
fails when a result differs from Node's.

```sh
lumen-cli compile scripts/bench-engines/categories.js --backend llvm --emit obj -o categories.obj   # then link it
python scripts/bench-engines/categories.py --jit target/release/lumen --aot ./categories \
    --limits scripts/bench-engines/categories-limits.json
```

With `--limits` it also fails when a kind of work takes more than 1.3 times (`--slack`) the ratio in that file. Run it
on a quiet machine before merging something that can change speed. After an improvement, write the file again with
`--save`, so that the gain is kept.

### Apple Silicon

Run from the repository root in an arm64 shell. The commands below use Node 24.18.1,
Rust 1.99.0 and Homebrew LLVM 22.1.8. Put the native Node binary on `PATH` first.
Build the CLI and the console runtime from the same commit. The latter is a separate
Cargo workspace with its own release settings.

```sh
export PATH="$(brew --prefix llvm@22)/bin:$HOME/.cargo/bin:$PATH"
export LUMEN_LLVM_LIB="$(brew --prefix llvm@22)/lib/libLLVM.dylib"
export PYTHONDONTWRITEBYTECODE=1
node -p "process.version + ' ' + process.arch"  # expect arm64
clang --version
rustc -Vv  # expect aarch64-apple-darwin

cargo build --release -p lumen-cli --no-default-features --features js,llvm --target-dir target
(cd examples/console-gc && CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
  cargo build --release --features dynamic-codecs --target-dir ../../target/runtime)

mkdir -p out
target/release/lumen-cli compile scripts/bench-engines/categories.js \
  --backend llvm --emit obj -o out/categories.o
clang -O2 -DLUMEN_HOSTED -Wno-missing-prototypes -I examples/console-gc/programs \
  -c examples/console-gc/programs/driver.c -o out/driver.o
clang out/driver.o out/categories.o target/runtime/release/liblumen_console_gc.a \
  -Wl,-stack_size,0x1000000 -o out/categories
file target/release/lumen-cli out/categories

caffeinate -i python3 scripts/bench-engines/categories.py \
  --jit target/release/lumen-cli --aot out/categories --rounds 6 --save out/arm64.json
```

The linker reserves a 16 MiB main stack for the driver's 14 MiB program stack.
The runner limits each process to 600 seconds. Compare the saved warm-time ratios with
an earlier run on the same Mac. The checked-in limits were measured on x64.

## Measuring JIT feedback across launches

For a baseline, leave `LUMEN_JIT_PROFILE_DIR` unset. To compare fresh and
repeat launches, build the same executable once and run it in separate
processes with an initially empty directory dedicated to the workload.

```sh
cargo build --release --locked -p lumen-js --bin lumen --features jit-profile
profile_dir="$(mktemp -d)"
LUMEN_JIT_PROFILE_DIR="$profile_dir" target/release/lumen program.js
LUMEN_JIT_PROFILE_DIR="$profile_dir" target/release/lumen program.js
```

The optional host adapter reads and replaces `lumen-guards-v1.bin` (at most
64 KiB). Use a private writable directory and one writer at a time. The
first successful run records guard failures. Later
runs can avoid repeating speculative choices for matching bytecode. The
file contains no executable code, process addresses, or guest values. Code
still compiles locally. The VM's `jit-profile` feature supports storage
provided by an embedder. The `jit-profile-file` feature adds the file adapter.

The JavaScript frontend normally lowers deferred bodies on demand. Set
`LUMEN_IR_AHEAD` to a positive function budget to measure eager work. Report
this setting, the Cargo profile, feedback state, and process CPU alongside
elapsed time, peak resident memory, and the result of the workload. Keep
instrumented runs separate from timed runs.

### Parallel object emission on macOS

Build the host compiler with `cargo build --locked --profile fast -p lumen-cli
--no-default-features --features js,llvm-parallel-macho`. This includes the LLVM
backend. For large native `--backend llvm --emit obj` builds, workers emit
relocatable objects and the CLI calls `/usr/bin/ld -r` in a private temporary
directory. Install the Xcode command line tools for the linker. The compiler
checks the architecture and symbols and falls back to joining LLVM bitcode if
the linker fails or the output is incompatible. Set `LUMEN_OPT_STATS=1` to see
whether a fallback occurred. Use `--llvm-threads 1` to bypass the host linker.
Explicit cross-target builds and console builds keep their usual path.

For large standalone compilation jobs, add `llvm-fast-codegen` to the CLI
features. This enables `lumen-llvm/fast-codegen`, independently of the object
linker. With LLVM 22 it skips machine common subexpression elimination,
machine sinking and branch folding (including during block placement).
It disables machine scheduling and machine loop-invariant code motion
both before and after register allocation. It also skips post-allocation
sinking and the machine peephole optimizer. IR optimizations still run.
The greedy register allocator limits its split region search to a
complexity budget of 512.
These options apply to the whole LLVM process, including other targets.
Use a separate compiler executable when comparing policies. Other LLVM
major versions keep their normal machine passes.

Compare both compiler CPU time and runtime on your input.
Set `LUMEN_OPT_STATS=1` to see streamed body IDs, part numbers,
input SSA instruction counts, LLVM block and instruction counts before
optimization, and the optimization and emission time of each part.
Times for different workers can overlap.

For large native macOS object builds, the optional CLI feature
`llvm-stream-macho` includes `llvm-parallel-macho`. It closes groups of
private callback bodies into bitcode while lowering, retaining shared
declarations, data and the entry points in a root module. Native emission
can begin on up to four closed groups during lowering. The remaining
workers share a budget based on instruction count, including groups
still in progress. The linker receives objects in source order. One function
can exceed that estimate. If the system linker fails, joining all the
bitcode requires more memory. Use `LUMEN_OPT_STATS=1` to see which path ran.
A single worker selected with `--llvm-threads 1` uses the ordinary module.

For native macOS object output with multiple workers, the streaming CLI
uses `MallocSpaceEfficient=1`, `MallocMediumZone=0` and
`MallocMaxMagazines=6` by default. macOS reads these settings at startup,
so the CLI replaces its own process once before opening the source.
The settings apply to the compiler process and its children. The calling
shell, generated programs and embedded library users are unaffected.
Setting any of the three variables explicitly skips this restart and
leaves allocator policy entirely to the caller. The effect depends on
the version of macOS. Compare the default and an explicit policy using
the same input and worker count.

```sh
/usr/bin/time -l target/fast/lumen-cli compile program.js --backend llvm \
  --llvm-threads 8 --emit obj -o program.o
/usr/bin/time -l env MallocSpaceEfficient=0 target/fast/lumen-cli compile program.js \
  --backend llvm --llvm-threads 8 --emit obj -o program.o
```

Record elapsed time, the sum of user and system CPU time, and maximum
resident set size in bytes. Report peak physical footprint separately.
