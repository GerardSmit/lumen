# JavaScript interpreter and compiled programs vs QuickJS-ng

This page describes how to run the comparison and records the results of two measurements. The
tables are a record of the builds and machine named with them, not of the current code. They measured
native images, an older form of ahead-of-time code that Lumen no longer has. The script compares the
[LLVM backend](llvm.md), so its AOT numbers cannot be compared with those tables.

[compare-aot.py](../scripts/bench-engines/compare-aot.py) runs the 14 JavaScript
microbenchmarks from Ember's `third_party/lumen/docs/benchmarking.md`. Supply the
same `scripts/bench-engines/bench.js` from that checkout (the file is not in the Lumen repository). Its own timing loop
and returned values are used unchanged for the full suite.

## Reproduce the comparison

Run these commands in PowerShell from the Lumen repository root. Set the first
two paths to your own checkouts. The reference QuickJS-ng revision is `6ec2310`
(0.18.0). Use a release build of the CLI. The runner builds the runtime library itself, with
optimization. It needs `clang` on PATH.

```powershell
$bench = "../ember/third_party/lumen/scripts/bench-engines/bench.js"
$quickjs = "../quickjs"
cargo build --locked --release -p lumen-cli --no-default-features --features js,llvm
cmake -S $quickjs -B target/ir-qjs-build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=clang
cmake --build target/ir-qjs-build --target qjs_exe
python -B scripts/bench-engines/compare-aot.py $bench --qjs target/ir-qjs-build/qjs.exe --rounds 2 --output target/compare.json --require-faster
```

- **Interpreter** runs `lumen-cli` with `LUMEN_NO_JIT=1`
  and `LUMEN_VM_JIT=off`. This is the usual bytecode interpreter. The separate
  reference AST walker is selected with `LUMEN_TIER=interp`.
- **AOT** compiles the script to an executable with `compile --backend llvm` and the
  [program driver](../examples/console-gc/programs/driver.c). The program has no interpreter,
  parser or JIT, so everything it does runs as machine code.
- **QuickJS-ng** runs the same script with its release `qjs` executable.

Use `--level size` or `--level none` to change the optimization level from its `speed` default. Use
`--only nbody` for one workload. The latter prepends the suite's `ONLY` selector. The runner clears
inherited `LUMEN_*` environment overrides for each child and rotates engine order between rounds. It
rejects any use of the runtime optimizer. Compilation runs in a separate process.

## Reading the result

Each case runs for at least 1.5 seconds and at least three inner rounds. The
script reports the best milliseconds per iteration. The runner takes the best
time for each engine and case across the requested outer rounds. It rejects
missing, duplicated, non-finite, inconsistent or mismatched results. The JSON
includes the input hash, every sample, the values, the sizes of the object and the executable,
and the wall time of the compiler process. Compilation and startup are outside the
script's timing loop.

Speedup is QuickJS-ng time divided by Lumen time. The overall score is the
geometric mean of the per-case ratios. A score above 1 means Lumen is faster
on this suite overall. `--require-faster` returns a failing exit status if
either score is at most 1.

A win on the geometric mean can include individual losses. Run on a quiet
machine and repeat to check close results.

## Focused checks

For changes to the comparison script, the runner's self-tests take less
than a second on the benchmark host and require no Rust build. For an IR
or VM change, select the affected tests first. The default test profile
avoids linking the release executables.

```powershell
python -B scripts/bench-engines/test_compare_aot.py
cargo test --locked -p lumen-codegen --lib opt::
cargo test --locked -p lumen-vm --test fold --test jit
cargo test --locked -p lumen-js --test js_image
```

With the release executables already built, a single workload takes
about five seconds plus startup and compilation. It is useful for
diagnosis. The full two-round comparison spends at least 126 seconds
timing the engines.

```powershell
python -B scripts/bench-engines/compare-aot.py $bench --qjs target/ir-qjs-build/qjs.exe --only entities --rounds 1
```

Run workspace regression coverage separately when shared changes affect
other languages.

```powershell
cargo test --workspace --locked --profile ci --exclude test262-runner --exclude node-compat-runner --no-fail-fast
```

## Release comparison with native images

Two rounds on Windows 11, Ryzen 9 5900X, Rust 1.98.0 and QuickJS-ng
0.18.0 on 16 December 2026. Other builds were active on the machine.
All 14 return values matched in both runs. The interpreter is unchanged
between the two runs. Its scores give an indication of timing variation.

| AOT level | Interpreter speedup and wins | AOT speedup and wins | Image bytes |
| --- | ---: | ---: | ---: |
| Size | 1.177x (9/14) | 1.521x (10/14) | 306,769 |
| Speed | 1.216x (10/14) | 1.619x (12/14) | 310,989 |

The default Size run installed 34 of 34 compiled prototypes. The VM
entered 25 distinct native functions in each round. All 14 workloads
also entered native code when run individually at both levels. No native
function was retired in the measured or isolated runs. The table shows
the best milliseconds per iteration in that run. Lower times are better.

| Workload | QuickJS-ng | Interpreter | AOT | QJS / interpreter | QJS / AOT |
| --- | ---: | ---: | ---: | ---: | ---: |
| loop | 102.000 | 53.000 | 19.333 | 1.92x | 5.28x |
| calls | 18.667 | 18.333 | 16.750 | 1.02x | 1.11x |
| nbody | 104.000 | 100.000 | 38.000 | 1.04x | 2.74x |
| matrix | 57.000 | 70.000 | 36.000 | 0.81x | 1.58x |
| typedArray | 155.000 | 105.000 | 91.000 | 1.48x | 1.70x |
| entities | 55.000 | 119.000 | 74.000 | 0.46x | 0.74x |
| alloc | 31.000 | 30.500 | 22.000 | 1.02x | 1.41x |
| vectors | 98.000 | 101.000 | 49.000 | 0.97x | 2.00x |
| closures | 17.667 | 6.000 | 8.333 | 2.94x | 2.12x |
| sort | 46.000 | 41.000 | 47.000 | 1.12x | 0.98x |
| strings | 39.000 | 35.000 | 43.000 | 1.11x | 0.91x |
| map | 32.000 | 32.500 | 43.000 | 0.98x | 0.74x |
| json | 90.000 | 36.500 | 38.000 | 2.47x | 2.37x |
| regexp | 6.000 | 6.111 | 5.091 | 0.98x | 1.18x |

Source SHA-256 is `439c00bee6dc2fad262f48c261f91dad81d903129a97799609ed905ad8d6de41`.

## Image compilation

The [Rust timing example](../crates/lumen-js/examples/image_compile_time.rs) measures a
[precompiled image](aot.md): parsing and encoding the script, then writing the image. The source is read
once outside the timed section. The example runs two warmups and eleven timed builds. It does not
execute the program.

```powershell
cargo build --locked --release -p lumen-js --example image_compile_time
target/release/examples/image_compile_time.exe $bench
```

The tables below are from an earlier version, which also built machine code into the image.

On the machine above we used the same example source and release settings
for main (`91100715`, default policy) and the four levels. Times below are
medians across 7 interleaved process runs per build. Each column has its
own median, so the first two may not add up exactly to the total.

| Build | Parse and bytecode (ms) | Build image (ms) | Total (ms) | Chunks | Image bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Main | 2.336 | 195.895 | 198.096 | 33 | 278,321 |
| Fast | 2.455 | 110.240 | 112.313 | 34 | 306,664 |
| Balanced | 2.429 | 128.126 | 130.237 | 34 | 314,980 |
| Speed | 2.454 | 136.808 | 139.263 | 34 | 310,884 |
| Size | 2.488 | 127.529 | 130.113 | 34 | 302,568 |

With the default Size policy the full build took 34.3% less time. The
script has 35 functions. The new image can include the destructuring loop
in the map workload and serializes one additional chunk. Image size grew
by 8.7%. The bytecode stage includes the parser, AST encoding,
function compilation and serialization. Those costs also affect scripts
that request bytecode alone. Active builds make small differences noisy.

### Structural image check

We measured the release image builder separately on the same input on
Windows 11 with a Ryzen 9 5900X. Each value is the median of 18 process
launches, alternating builds, after two warmup rounds. Both builds translated
two independent decodes and checked that they agreed. Other builds were
running during the test.

| AOT level | Compared printed IR | Compared structures | Image bytes in both builds |
| --- | ---: | ---: | ---: |
| `size` | 193.05 ms | 138.99 ms | 292,753 |
| `speed` | 202.51 ms | 151.42 ms | 301,069 |

Structural comparison includes signatures, alias and call effects, symbols
and entry metadata, and releases the second translation before optimization.
These measurements preceded the addition of shared derived constructors.
Supported bodies and final image sizes can change between builds.
