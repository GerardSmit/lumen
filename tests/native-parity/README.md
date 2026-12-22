# Twine native parity in TypeScript

Each `.ts` file ports the C# `Program.cs` in Twine's `tests/native-parity/<name>`.
The ports run as independent scripts. Keep the workload dimensions, algorithms,
random streams, output order and arithmetic semantics when adding cases. Use
`number` where the fixture's integer range is exact, typed arrays for fixed-width
storage, and `bigint` where the C# arithmetic requires wider precision. Apply
explicit width truncation where C# wraps.

A file is named after its Twine case. The ports numbered up to 497 are the 497
cases of Twine commit `d0bc149`; the files with higher numbers port cases added
to Twine after it. The runner reads the C baseline and expected output from the same
Twine case directory. Point it at an extract of that commit to reproduce the
original inventory while the Twine worktree is changing.

Shared adapters are under `support/`. File, compression, and worker cases use
Node's host APIs. Numeric and text cases use JavaScript values, typed arrays,
and shared TypeScript adapters for the .NET operations they exercise.

## Run the comparison

Use an x86-64 host with Python, a Node release that can strip TypeScript types,
Clang, `llvm-size`, `llvm-objdump`, and an LLVM-enabled `lumen-cli`. Build
the hosted console runtime from the same Lumen source as the CLI. The runtime
archive is `lumen_console_gc.lib` on Windows and `liblumen_console_gc.a` on
Unix. The regular [console program runner](../../examples/console-gc/programs.py)
uses the `trace,dynamic-codecs` features for its base archive.

```powershell
cargo build -p lumen-cli --jobs 2
cargo build --manifest-path examples/console-gc/Cargo.toml --release --jobs 2 --features trace,dynamic-codecs --target-dir target/native-parity-runtime
python examples/console-gc/native_parity.py D:/Sources/twine/tests/native-parity --lumen target/debug/lumen-cli.exe --archive target/native-parity-runtime/release/lumen_console_gc.lib
```

The runner checks Node, Clang's C executable and Lumen's linked LLVM executable
against the recorded stdout and successful termination. It writes one
disassembly per object, the Lumen compile log, and `report.json` under
`target/native-parity`. Use `--filter 001 003` for selected case prefixes.
Unported cases and failed checks return a nonzero exit status.

The default comparison uses Lumen's speed pipeline and Clang `-O3` for
x86-64-v2, with floating-point contraction disabled to preserve the operation
order. The object metrics count executable text bytes and static call sites,
including program initialization and emitted library functions. The runtime
call counts include direct calls with relocations to named Lumen helpers.
These metrics measure generated code size and structure. Instruction
frequency requires runtime profiling. Use `--llvm-opt size` for a separate
Lumen size run and `--out` to retain both outputs.

The hosted driver defaults to 256 slab chunks. With the embedded heap profile
this sets an 8 MiB limit that also caps one typed-buffer allocation. Use
`--slab-chunks 2048` to check a large-buffer case with 64 MiB. Keep the
allocation limit in the report when comparing runs.

## What the assembly shows

The Windows x86-64 speed build emitted the following text sections. These
are pre-link object sizes from the existing LLVM-enabled CLI and runtime
archive, with Clang 22.1 generating the C baseline.

The initial assembly batch covered 49 cases. Node and Clang's C executable
matched the recorded output in all 49. Lumen emitted and linked all 49
objects. Its native runs produced 33 output matches, 13 timeouts at 20
seconds, and 3 out-of-memory exits with the default driver limit. The
remaining ports are pending runtime and assembly validation.

| Case | C text bytes | Lumen text bytes | C call sites | Lumen call sites |
| --- | ---: | ---: | ---: | ---: |
| Collatz | 252 | 14,791 | 6 | 144 |
| Mandelbrot | 642 | 22,839 | 6 | 190 |
| Quicksort | 1,190 | 228,715 | 13 | 1,836 |

Collatz spends much of its static call budget on the managed ABI. There are
81 call sites for `lumen_d1_clear`. Keeping proven unboxed values out of the
managed slot path is a direct optimization target. Closures and globals that
are proven stable can also use direct calls and scalar arguments where their
JavaScript semantics permit it. See the [LLVM managed lowering](../../crates/lumen-vm/src/bytecode/jit/llvm/dynamic/body.rs).

Quicksort's `Int32Array` activates a library block that registers the entire
typed-array family, DataView, Buffer and text codecs. More precise library
reachability could shrink the object before LLVM optimization. Specializing
proven typed-array read and write sites could also remove calls from the
kernel itself. Both changes need to preserve observable binding, bounds and
buffer behavior. See the [JavaScript AOT library](../../crates/lumen-js/src/ir/library.rs)
and [managed indexed access](../../crates/lumen-vm/src/managed/dynamic/table/access.rs).

Mandelbrot already emits scalar SSE2 arithmetic. The bit-tricks case also
shows a missed instruction selection opportunity. Clang recognizes its
bit-clearing popcount loop and emits `popcntl`. Once the TypeScript operand is
proved to be a 32-bit word, recognizing the same idiom could replace that
loop with LLVM's population-count intrinsic.

The sieve constructs a 16,000,000-byte buffer, which exceeds the default
driver's per-buffer cap. Use the higher slab limit to distinguish this
configuration limit from a computation or compilation failure.
