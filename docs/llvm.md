# LLVM backend

Native code comes from [Lumen IR](lumen-ir.md) only. Every language is translated to Lumen IR and
the shared lowering turns that into LLVM IR through the LLVM C API. Lumen verifies the module and
writes it directly. Textual IR is available for inspection. Both representations describe the same
[LLVM IR](https://llvm.org/docs/LangRef.html#introduction).

The [Let's Settle This compiler review](letssettlethis-llvm/README.md) follows a JavaScript game
from its bundled entry to LLVM and a native object. It includes an IR inspector, runtime call
counters and full-state checks for the two headless workloads.

Choose an interface for the code you want to run.

| Goal | Command | Runtime requirements |
| --- | --- | --- |
| Compile a whole program to native code | `lumen-cli compile game.ts --backend llvm --emit obj` | Link the object with the target runtime services |
| [Run a program as WebAssembly](#webassembly) | `python examples/console-gc/wasm.py game.ts --out build` | Node or a browser |
| [Use the LLVM backend from Rust](#embedding) | `lumen_llvm::Module` | The LLVM C library |

The JIT does not use LLVM: it compiles bytecode with Lumen's own code generator.

## Setup

Build the full CLI with `cargo build -p lumen-cli`. For Luau and LLVM alone use
`cargo build -p lumen-cli --no-default-features --features luau,llvm`. See the
[CLI feature combinations](cli-features.md).

The host compiler loads a shared library with the LLVM C API, including the pass builder. Running
a program, and the JIT, need no LLVM installation. The loader
tries `LLVM-C.dll` on Windows, `libLLVM.dylib` on macOS, and `libLLVM.so` and versioned names on
Linux. Override discovery with the path to a trusted library. For example, in PowerShell use

```powershell
$env:LUMEN_LLVM_LIB = 'C:\Program Files\LLVM\bin\LLVM-C.dll'
```

The commands below assume `lumen-cli` is on the path. Use a matching LLVM toolchain to read the
bitcode. The LLVM build determines which CPU backends are available.

## Whole programs

```sh
lumen-cli compile game.ts --backend llvm
lumen-cli compile game.ts --backend llvm --emit llvm-ir -o game.ll
lumen-cli compile game.ts --backend llvm --emit obj --llvm-opt size -o game.o
```

JavaScript, TypeScript, Python, Luau, GDScript and Pascal Script sources are accepted. `.lbc` and
`.lmc` images are not.

### Size-optimized standalone executables

On macOS and Linux, build a single native executable with the console fixture's
host adapter. The compiler needs LLVM and the desired frontend. Managed programs
also need Cargo to build the selected target services.

```sh
python3 examples/console-gc/standalone.py --lumen target/release/lumen-cli app.js -o app
python3 examples/console-gc/standalone.py --managed --lumen target/release/lumen-cli app.js -o managed
```

Use `--managed` to always open a module and run its compiled functions with the VM
context, heap and collector, including programs that only print constants. This
uses `--llvm-opt size` without `--llvm-standalone`. With no override the adapter
uses `--llvm-standalone --llvm-opt size`. All frontends use the same
decision after IR optimization. The CLI reports one of two host ABIs on stderr.

* `runtime ABI: output` exports `int lumen_program_start(void)`. Supply
  `void lumen_host_write(uint32_t channel, const uint8_t *bytes, uint32_t length)`
  for output. Each call writes one byte range to stdout (0) or stderr (1).
  The compiler must prove all initializers need only plain writes of constant
  text. Calls with unknown targets, suspension, exports, or other effects
  keep the managed ABI. This mode needs no heap or VM archive.
* `runtime ABI: managed` uses the ordinary module entry points. Build
  `lumen-vm` with defaults disabled, `aot-dynamic-base`, a GC preset, and all
  features listed on the `runtime features:` line. The same selection works
  without `--llvm-standalone`. Rebuild the archive when the feature set changes.

The base retains managed values, module loading, the VM heap and collection.
The standalone adapter specializes the dispatcher to the numeric intrinsic IDs
reported by the compiler. Cargo features control which implementations and
external dependencies are available during compilation. For example,
plain text printing needs `aot-lib-output`, numeric display adds
`aot-lib-numbers`, and arbitrary values can require `aot-lib-display` and
object services. The compiler uses proven IR types, emitted runtime calls,
and the module's globals, methods and constants. Computed keys, reflection,
implicit user callbacks and language initialization can keep additional methods.
`aot-lib-clock` supplies monotonic and epoch readings. The hosted linker
installs the clock for clock users, calendar operations and timers. It runs
the jobs loop only with fiber support.
`aot-lib-quick` enables optional register fast paths for speed. For shared
archives, `aot-dynamic-core` retains the common builtins and `aot-dynamic`
includes the broader standard library. Optional codecs and fibers remain
separate. Use the same feature set when checking the final linked executable.

For a closed module, native calls with known targets can discard namespace
setup. Luau retains its globals when the environment escapes. Pascal keeps
library wrappers for indirect calls and argument padding. Python can omit
its startup prelude when native resolution leaves only supported primitive
operations. Imports, keyword wrappers and unresolved globals keep the prelude.
GDScript follows native class and value dependencies and preserves all
methods of a live class for computed access.

Use `--llvm-runtime-manifest` to write a version 1 JSON report alongside the output
(`game.o` produces `game.runtime.json`). Read it only after successful compilation.
Rust embedders enable `lumen-vm/aot-runtime-manifest` and call
`Compiler::runtime_manifest()` after lowering, before consuming the compiler.
The sorted `features` list includes the managed base. Pass it to a separate
target build of `lumen-vm` with defaults disabled and choose the host's heap
geometry and binding requirements separately. The `output` ABI has no VM features.
Reject unknown versions and unsupported ABIs. The report lists direct requests,
before Cargo expands dependencies. For managed text output it looks like this.

```json
{"version":1,"abi":"managed","features":["aot-dynamic-base","aot-lib-output"],
 "intrinsics":[1],"image":1536,
 "requirements":{"heap":true,"gc":true,"interpreter":false,"jit":false}}
```

The sorted `intrinsics` array contains runtime dispatch roots and their
transitive callees. Calls lowered directly to machine code or to a named native
symbol need no dispatch entry. For a closed Rust target, enable `aot-specialize`
alongside the reported features and set `LUMEN_AOT_INTRINSICS` to the array
joined with commas when building the archive. For example, `1,41` selects
Print and Sin. An empty string selects no entries. Cargo tracks the environment
variable as a build input. An unset variable keeps the full dispatcher for
the compiled capabilities. Shared archives serving unrelated modules should
omit specialization. A new program can require a different set of IDs even
when its feature list is unchanged.

The managed manifest also reports `image`, a bit mask of records used by
the final module. Pass its decimal value as `LUMEN_AOT_IMAGE` alongside the
intrinsic selection. The standalone adapter sets both variables. The loader
checks section lengths, constant tags and function signatures, rejecting any
module that requires an omitted capability. An unset mask enables all record
types supported by the archive. The mask is defined in
`lumen_vm::aot_abi::dynamic::image_requirements`.

Specialized contexts retain the same heap and cycle collector. They reuse
the workspace reserved at context creation for allocation pressure, explicit
collection and shutdown. An independent GDScript entry can run directly when
the script requires no published methods, instance state or initialization.
Entries that rely on a receiver or script globals keep the class setup.

The optional `--compact` flag on the standalone adapter builds Rust's
`core` and `alloc` for size with nightly and the `rust-src` component. It uses
immediate abort on internal Rust panics. Program exceptions and normal VM
diagnostics use the same managed ABI. The default uses the installed sysroot.

Omit `--llvm-standalone` for the stable managed interface used by embedders.

### Managed module interface

The module holds the program image, one native body for every function and two host entry points,
`lumen_program_open` and `lumen_program_main`. The compiler reports the runtime features the
program calls into. Use the reported features with the core or the aggregate runtime. Nothing checks the annotations of a TypeScript program,
so they are [expected types](lumen-ir.md#known-types-and-class-layouts): a function tests them once and runs
faster code when they hold, and a value of another type behaves as it does without annotations.

Whole programs can call the target's `lumen_math_*` C exports directly for guarded numeric
operations such as sine, cosine and rounding. The target feature `aot-dynamic` includes
`aot-number-math` and `aot-time-math`, with their `aot-math` dependency. The compiler feature `aot-dynamic-lowering`
only needs their signatures. Rebuild an older runtime archive if it lacks an imported
symbol. A runtime type check can select ordinary dispatch, but all surviving imports
must resolve at link time.

- `--emit llvm-bc` is the default. `--emit bitcode` is an alias.
- `--emit llvm-ir` prints the module to a `.ll` file. Use `--llvm-opt none` to inspect the lowering
  before optional optimization.
- `--emit obj` emits a relocatable object.
- `--llvm-opt speed` (the default) runs Lumen's speed passes and LLVM's `default<O3>` pipeline.
  `size` selects Lumen's size passes and LLVM's `default<Oz>`. `none` skips both optional IR
  pipelines.
- A program of more than about 40,000 LLVM instructions is divided in parts, which several threads
  optimize and compile. `--llvm-threads N` sets how many (default: one per core, at most 8). The
  output does not depend on it. Every thread holds the part it works on, so fewer threads take less
  memory. For ELF and COFF on x86-64 and AArch64 the objects of the parts are joined into one. For
  other targets, bitcode and IR, the optimized parts are linked into one module again, and one thread
  generates its code. `LUMEN_OPT_STATS=1` prints the time each part takes.
- `LUMEN_OPT_LEVEL=fast|balanced|speed|size` overrides the [shared SSA optimizer](ir-optimizer.md)
  when optimization is enabled.
- `--llvm-dynamic-export NAME/ARITY` adds a C wrapper for a program global that takes `ARITY`
  doubles. The wrapper takes the context, the doubles and a pointer to the result. A parameter
  with a declared number or bool type gets a converted value, and a number that does not fit is an
  error. A parameter declared as text or as an object cannot be exported. See
  [a C game loop](../examples/console-gc/GAME.md) that calls such functions.
- `--llvm-native NAME` names a [native module](lumen-ir.md) that the linked runtime registers.
  `--llvm-native NAME=FILE` also reads the module's signatures, for languages that resolve names
  or check calls before the program runs, and to run [natives in place of their calls](bind.md#natives-that-compilers-can-see-into).
- `-o PATH` overrides the destination. By default the entry extension becomes `.bc`, `.ll`,
  `.obj` on Windows, or `.o` for other targets.

Set `LUMEN_VM_JIT_LOG=1` to print the Lumen IR the lowering receives and `LUMEN_OPT_STATS=1` for
the time each step takes.

## Cross-compilation

```sh
lumen-cli compile examples/console-gc/move.luau --backend llvm --target armv5te-none-eabi --llvm-cpu arm946e-s --emit obj -o ds.o
lumen-cli compile examples/console-gc/move.luau --backend llvm --target armv6k-none-eabihf --llvm-cpu mpcore --llvm-features +vfp2 --emit obj -o ctr.o
```

An object without `--target` is built for this machine before it is optimized. On x86-64 it
assumes x86-64-v2 (SSE4.2 and POPCNT, which Windows 11 requires), so rounding is an instruction
rather than a call; pass `--target` with `--llvm-cpu x86-64` for older processors. Bitcode and IR
without `--target` stay portable.

`--llvm-cpu` and `--llvm-features` use LLVM's names for the target and need `--target`. For
feature lists use a comma between entries, such as `+vfp2,-neon`. `--llvm-console portable` emits
target-neutral bitcode or IR with the console ABI. `--llvm-console NAME` takes the triple, CPU and
features of that console from `examples/console-gc/targets.json`. The console SDK supplies startup
code, the linker script, compiler support routines and packaging.

If the local LLVM library lacks a target such as PowerPC or MIPS, emit bitcode without `--target`
and use a compatible LLVM toolchain to generate the object.

## WebAssembly

```sh
python examples/console-gc/wasm.py game.ts tool.py --out build
node examples/console-gc/programs/wasm.mjs build/game.wasm
```

`wasm.py` compiles each entry for `wasm32-unknown-unknown`, builds the dynamic runtime with the
`wasm-host` feature of `examples/console-gc` and links both with `wasm-ld`. The result is one
module that holds the program and its runtime. It needs no code generation at run time, so it also
runs where a page's policy forbids that. A small program is 4 MB (JavaScript) to 6 MB (Python) before
compression.

The module imports `lumen.write(channel, bytes, length)` and `lumen.clock(source)` and exports
`memory` and `lumen_run`, which returns 0 when the program finished, 1 after an uncaught error and
77 when the runtime refused an operation. `load(source, write)` from `programs/wasm.mjs` supplies
the imports in a browser or in Node.

The module uses SIMD, bulk memory, sign extension and saturating conversions. A WebAssembly engine
keeps the frames of a module on its own stack, which the program cannot measure. The runtime
estimates its use from the live calls and their registers and raises a stack overflow the program
can catch at about 2000 plain calls, fewer when a function keeps many values.

`python examples/console-gc/programs.py --wasm --origin acceptance` compares the acceptance programs
with the hosted engine.

## Embedding

`lumen_llvm::Module` accepts a shared `lumen_codegen::Function`. Use `define` for each symbol,
`optimize` for the module, then `bitcode`, `ir`, `object` or `jit`. Set a target before
optimization when the destination is known. At this level, a direct import `N` names
`lumen_import_N`, a symbolic address names the slot `lumen_symbol_N` and a trap calls the
non-returning `lumen_trap`. Keep the JIT engine alive while using addresses from it.

`lumen_vm::bytecode::jit::llvm::Compiler` adapts a Lumen IR module to this API. Create it with
`for_function`, request wrappers with `export_dynamic`, call `add_program` with the `ir::Module`
and `finish` once.
