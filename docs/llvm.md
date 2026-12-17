# LLVM backend

Use `lumen-cli compile FILE --backend llvm` to emit binary LLVM bitcode. Lumen builds
typed SSA, constructs an LLVM module through the LLVM C API, verifies it and writes
the module directly. Textual IR is available for inspection. Both representations
describe the same [LLVM IR](https://llvm.org/docs/LangRef.html#introduction).

Choose an interface for the code you want to run.

| Goal | Command | Runtime requirements |
| --- | --- | --- |
| Compile on first use | `lumen-cli --llvm game.ts` | Lumen and LLVM on the host |
| Reuse compiled IR | `lumen-cli --llvm-bitcode game.bc game.ts` | Lumen, the original input and LLVM on the host |
| Run a linked VM module | `lumen-cli --llvm-library ./game.dll game.ts` | Lumen and the original input, with native code from the linked library |
| Call a typed function from C | `lumen-cli compile math.ts --backend llvm --llvm-function scale` | Link `math.bc` with the application and its target support libraries |

## Setup

Build the full CLI with `cargo build -p lumen-cli`. For C# and LLVM alone use
`cargo build -p lumen-cli --no-default-features --features cil,llvm`. Add
`interop` if the hosted program calls native libraries. The experimental
managed lowering is available through `llvm-managed`. See the
[CLI feature combinations](cli-features.md).

The host compiler loads a
shared library with the LLVM C API, including the pass builder and MCJIT. Other
Lumen backends and prelinked modules work without an LLVM installation. The
loader tries `LLVM-C.dll` on Windows, `libLLVM.dylib` on macOS, and `libLLVM.so`
and versioned names on Linux. Override discovery with the path to a trusted
library. For example, in PowerShell use

```powershell
$env:LUMEN_LLVM_LIB = 'C:\Program Files\LLVM\bin\LLVM-C.dll'
```

The commands below assume `lumen-cli` is on the path. Use a matching LLVM
toolchain to read the bitcode. The Windows examples were tested with LLVM 22.
The LLVM build determines which CPU backends are available.

## VM modules

```sh
lumen-cli compile game.ts --backend llvm
lumen-cli --llvm-bitcode game.bc game.ts
lumen-cli compile game.ts --backend llvm --emit llvm-ir -o game.ll
lumen-cli compile game.ts --backend llvm --emit obj --llvm-opt size -o game.o
clang -shared game.o -o game.dll
lumen-cli --llvm-library ./game.dll game.ts
```

On Linux use a `.so` name. On macOS use `clang -dynamiclib` and a `.dylib`
name. Pass loading options before the input filename. Script arguments after the
filename are left alone.

- `--emit llvm-bc` is the default. `--emit bitcode` is an alias.
- `--emit llvm-ir` prints the module to a `.ll` file. Use `--llvm-opt none`
  to inspect the lowering before optional optimization.
- `--emit obj` emits a relocatable object. VM objects use the host ABI and
  export a table named `lumen_llvm_exports_v1`.
- `--llvm-opt speed` (the default) runs Lumen's speed passes for VM bodies
  and LLVM's `default<O3>` pipeline. `size` selects Lumen's size passes
  and LLVM's `default<Oz>`. `none` skips both optional IR pipelines.
- `LUMEN_OPT_LEVEL=fast|balanced|speed|size` overrides the
  [shared SSA optimizer](ir-optimizer.md) for newly compiled VM bodies when
  optimization is enabled. LLVM still uses the selected `--llvm-opt` pipeline
  and handles vectorization. Standalone scalar exports go directly to LLVM.
  An explicitly loaded module retains the optimization choices from its build.
- `-o PATH` overrides the destination. By default the entry extension becomes
  `.bc`, `.ll`, `.obj` on Windows, or `.o` for other targets.

**Only load trusted bitcode and libraries.** Either can execute native code.
The VM cache is separate from signed Lumen images. No file is loaded implicitly.

The original input supplies initializers, constants, closures, runtime bindings
and bytecode fallback. A cache lookup first checks the prototype's shape, then
matches a digest of its typed SSA, imports and layout. The loader reconstructs
the current instance's live bindings. A changed or unsupported function keeps
normal VM execution. Changes to values that are loaded through bindings can
reuse the same code. Rebuild VM modules with the same Lumen build and ABI as
the runtime. A digest check does not authenticate a module.

Set `LUMEN_VM_JIT_LOG=1` to see refusals and which functions actually install
LLVM code. The compile report counts prototypes, guarded parameters and
front-end refusals. A prototype can contain calls to runtime helpers or exits
to the interpreter. The ordinary Lumen tiering and debugger rules still apply.

### Measuring hosted execution

Use `lumen-cli --llvm --llvm-stats game.dll` for one run or put
`--llvm-stats` before `--llvm-bitcode game.bc` or `--llvm-library game.dll`.
`LUMEN_LLVM_STATS=1` also enables the summary on the VM thread. The CLI
writes it to stderr and keeps program output on stdout.

| Counter | What it measures |
| --- | --- |
| `installed` | Prototype installations with a usable LLVM entry |
| `unmatched`, `unavailable` | Missing cached shapes and attempted installations that could not supply code |
| `vm_entries` | Transfers from the VM into LLVM. One transfer may include multiple nested native calls |
| `tail_calls` | Tail transfers directly into an installed LLVM body, reusing the existing native frame |
| `completed`, `resumed`, `guard_failures` | Returns, requests to resume bytecode and entry guard misses |
| `exceptions`, `suspended` | Transfers ending in a throw or a yield, including cooperative pauses |
| `numeric_sites` | Guarded, direct numeric call sites in installed bodies |
| `numeric_attempts`, `numeric_calls`, `numeric_fallbacks` | Visits to these sites, successful calls and transfers to ordinary managed dispatch |

An installation count alone gives no execution coverage. Use
`LUMEN_VM_JIT_LOG=1` as well for method names, rejection reasons and a
sample of resume locations. With both logging and statistics enabled,
on-demand compilation instruments the first observed entry to each method,
including direct calls from compiled code. Disable logging for timings.
Cached modules report entries seen at the VM boundary and by the native
tail-call loop. Inlined code and specialized numeric callees have no separate VM entry.

Absence of a numeric site means the original
VM call still handles that operation. Ordinary managed calls and GC polls
can occur even when the summary has zero resumes.

## Language coverage

All adapters reuse the shared bytecode translator. They compile functions
without running the user's entry point. The input extension selects the
adapter. Each language needs its corresponding CLI feature.

| Input | Compilation and type information |
| --- | --- |
| JavaScript, TypeScript, JSX, TSX | The module walker visits resolved inputs. `--script` selects a classic script. The `typed` feature supplies numeric and boolean facts from TypeScript or recognized JSDoc annotations. |
| Luau and Lua | Nested prototypes are visited. Luau type information supplies parameter guards. |
| GDScript | The compiled script supplies method prototypes and parameter masks. |
| Pascal Script | The compiler supplies guards for eligible scalar value parameters. |
| Python | Nested code objects that translate to shared bytecode can use LLVM. Python values retain their dynamic semantics. |
| C# and other compatible CIL | Pass the managed `.dll` built by the .NET SDK. The compiler visits method bodies in that assembly. Open generic methods need a runtime instantiation. |

JavaScript and TypeScript ES module initialization runs in the interpreter.
A module containing only top-level statements can have no shared bytecode
functions to compile. Put work you want to compile in a function.

A runtime guard checks a value before using an unboxed representation. For
example, JavaScript can still call an annotated TypeScript addition with two
strings and get concatenation. Eligible numeric loops spend less time checking
tags and calling helpers. Dynamic operations, runtime calls and GC polls use
the same frame, handle ownership and exit conventions as the shared VM JIT.

To compare one numeric loop with and without annotations, run

```sh
python -B scripts/bench-engines/llvm.py target/debug/lumen-cli
```

Use `target/debug/lumen-cli.exe` on Windows. The script checks the number of
guards, verifies LLVM installation, discards the first call, compares the
numeric results and reports median loop time and the sizes of both IR
formats. Bitcode usually reduces the size of VM modules. A tiny standalone
function can be smaller as text. This timing measures a warm loop
separately from loading and compilation. Results depend on the workload and CPU.

## Standalone functions and cross-compilation

For a small piece of game logic that should run directly on a target CPU, select
one function by name. Lumen derives its C signature from parameter types and
the returned scalar. The generated module contains no VM frame or import table.
For example, save this in `math.ts`.

```ts
export function scale(x: number, y: number): number {
    return x * y + 3.5;
}
```

```sh
lumen-cli compile math.ts --backend llvm --llvm-function scale -o scale.bc
lumen-cli compile math.ts --backend llvm --llvm-function scale --emit llvm-ir -o scale.ll
```

Call it as `extern double scale(double, double)`. For a host executable, link a C
caller with `clang main.c scale.bc -o probe`. Without `--target`, standalone
bitcode has no target triple. The consuming toolchain chooses the layout.
Object output defaults to the host. A direct C caller must honor the reported
argument and result types.

If the local LLVM library lacks a target such as PowerPC or MIPS, emit the
standalone `.bc` without `--target`. Use a compatible LLVM toolchain that
includes the target to generate the object. For example, for a PowerPC 750
and a little-endian MIPS32 CPU use

```sh
llc -mtriple=powerpc-unknown-none-eabi -mcpu=750 -filetype=obj scale.bc -o ppc.o
llc -mtriple=mipsel-unknown-none-elf -mcpu=mips32 -filetype=obj scale.bc -o mips.o
```

| Reported type | C type |
| --- | --- |
| `I32` | `int32_t`, including booleans encoded as 0 or 1 |
| `I64` | `int64_t` |
| `F32` | `float` |
| `F64` | `double` |

For integer work on a small ARM CPU, start with a method like this in a C#
project and build the assembly with `dotnet build -c Release`.

```cs
public static class MathOps {
    public static int ScaleInt(int x, int y) => unchecked(x * y + 3);

    public static double lumen_move(double position, double speed) {
        double next = position + speed;
        if (next >= 256) return next - 256;
        return next;
    }
}
```

Use the path to the project's managed DLL in place of `Game.dll`.

```sh
lumen-cli compile Game.dll --backend llvm --llvm-function MathOps::ScaleInt --target armv5te-none-eabi --llvm-cpu arm946e-s --emit obj -o ds.o
lumen-cli compile Game.dll --backend llvm --llvm-function MathOps::ScaleInt --target armv6k-none-eabi --llvm-cpu mpcore --emit obj -o ctr.o
llvm-nm ds.o
llvm-readobj --file-headers --arch-specific ctr.o
```

These commands produce ARM objects for linking into an application with a
matching ABI. They cover the ARM9 in the DS Lite and the application ARM11 on
the 3DS. The exported symbol is `ScaleInt`. The console SDK still supplies
startup code, the linker script, compiler support routines and packaging.
Floating-point arithmetic can introduce dependencies such as `__aeabi_dmul`
and `__aeabi_dadd`. Match the CPU, calling convention and floating-point
settings to the rest of the application. This backend does not port Lumen's
runtime or produce a bootable console binary.

For an ARM11 build using the hard-float calling convention, request the
MPCore CPU and VFPv2 explicitly. The flags below give `scale` double-precision
arguments in `d0` and `d1` and the result in `d0` with LLVM 22.

```sh
lumen-cli compile math.ts --backend llvm --llvm-function scale --target armv6k-none-eabihf --llvm-cpu mpcore --llvm-features +vfp2 --emit obj -o scale.o
llvm-readobj --arch-specific scale.o
llvm-objdump --mcpu=mpcore --mattr=+vfp2 -d scale.o
```

`--llvm-cpu` and `--llvm-features` use LLVM's names for the target. For
feature lists use a comma between entries, such as `+vfp2,-neon`. The
settings are also saved as function attributes in bitcode. Check the ELF ABI
attributes before linking, especially when mixing objects from different tools.

The basic standalone interface accepts fixed-arity functions with scalar
arguments, optional leading numeric records and a single scalar result.
A frontend that supplies a closed numeric call graph can also export
aggregate inputs, output buffers, mutable borrows and void results. It supports
numeric constants, moves, arithmetic, comparisons, branches,
counted loops and selected conversions. It rejects ambiguous names, dynamic
types, inconsistent representations across branches and operations requiring a
VM callback or exception path. For example, a function that calls `console.log`
belongs in a VM module. C# methods must be static. GDScript static methods omit
the implicit receiver. Use `LUMEN_VM_JIT_LOG=1` to see the failing bytecode.

### C# vector math

The CIL translator can keep the fields of a small numeric struct in separate
registers across copies, arithmetic and eligible inlined calls. LLVM receives
ordinary typed values, including loop-carried fields. This works for custom
structs and common operations on the CoreLib types `Vector2`, `Vector3` and
`Vector4`. For example, build this class into `Game.dll`.

```cs
using System.Numerics;

public static class Game {
    static Vector3 Advance(Vector3 p, Vector3 velocity, float dt)
        => p + velocity * dt;

    public static float Height(float speed, float dt, int steps) {
        var p = new Vector3(1, 2, 3);
        var velocity = new Vector3(0, speed, 0);
        for (int i = 0; i < steps; i++) p = Advance(p, velocity, dt);
        return p.Y;
    }

    public static float AreaSquared(float x, float y, float z) {
        var a = new Vector3(x, y, z);
        var b = new Vector3(2, -1, 3);
        var c = Vector3.Cross(a, b);
        return Vector3.Dot(c, c);
    }
}
```

```sh
lumen-cli compile Game.dll --backend llvm --llvm-function Game::AreaSquared --emit llvm-bc -o area.bc
lumen-cli compile Game.dll --backend llvm --llvm-function Game::AreaSquared --emit llvm-ir -o area.ll
lumen-cli compile Game.dll --backend llvm --llvm-function Game::Height --emit llvm-ir -o height.ll
lumen-cli compile Game.dll --backend llvm --llvm-function Game::AreaSquared --target armv6k-none-eabihf --llvm-cpu mpcore --llvm-features +vfp2 --emit obj -o area-3ds.o
lumen-cli compile Game.dll --backend llvm --llvm-function Game::AreaSquared --target armv5te-none-eabi --llvm-cpu arm946e-s --llvm-features +soft-float --emit obj -o area-ds.o
```

The C signature is `float AreaSquared(float x, float y, float z)`. The input
`(1, 2, 3)` returns `115.0f`. The locals need no managed storage. The DS Lite
object still needs the target toolchain's software floating-point routines.

In `Height`, the helper accepts and returns vectors by value. The translator
inlines the helper and splits the vectors into fields before LLVM builds the
loop. Inspect `height.ll` for the running height, typically a `phi float`, and
the absence of a call to `Advance`. For example, `Height(2, 0.5f, 4)` returns
`6.0f`. Unused fields can disappear entirely.

The translator also recognizes arithmetic on CoreLib `Quaternion`, `Matrix3x2`
and `Matrix4x4` values. On .NET 11 this includes composing 2D transforms,
applying them to points and normals, and inverting a 2D transform in
place. The translator reads all six inputs before writing the inverse.
A singular transform returns false and sets all six components to NaN.
Math that depends on a different CoreLib implementation stays managed.

### C# structs across calls

A non-generic entry point can call closed generic helpers such as
`Copy<Vector3>(v)`. The compiler specializes each method using the exact
arguments of both the declaring type and the method. The constraints must
hold and all type arguments must have a dense numeric layout. Dynamic
lookups, managed references, byref-like types and required class
initializers still need the hosted runtime. Direct tail calls with the same
numeric return layout can forward their results immediately. Recursion
and tail calls that need pinned managed arguments remain hosted.

When every use of a private box is an exact value read in one basic block,
the translator can keep a small reference-free struct in its value form.
Each read has value semantics, even if a call changes the original.
An interior pointer from `unbox` must be consumed immediately by a field
or value read. Any other use keeps the box.
A fallback that reaches a shared unbox directly can forward its value
across the join. The incoming object on the other path keeps its null and
type checks. Object identity and escaping references keep the box.

An `UnsafeAccessor` can name a private method on a numeric struct. The same
generated forwarding body is available for hosted compilation and standalone
export. It must pass the same checks as a method with explicit IL. A borrowed
receiver stays a pointer and a returned struct follows the standard output
buffer convention.

Conversions between `float` and `double` preserve the declared precision at
calls and returns. Where incoming single and double values join at a double
conversion, standalone compilation can widen each single on the incoming edge.
No change is made to other successors of the same branch.

For `Unsafe.BitCast`, fields with matching offsets and widths can stay in
registers. Reinterpreting a `Vector3` as three 32-bit integers preserves
each bit, including NaN payloads and signed zero. A change in field
boundaries can still require a temporary. `Unsafe.Unbox<T>` returns a
checked interior reference to the original object and needs the hosted
runtime when that reference escapes.

The same analysis can remove a small, reference-free class instance or
record. The constructor must only call the base object constructor and copy
like-typed arguments to fields. Reads must use those fields directly or a
nonvirtual getter consisting of a single field read. Virtual dispatch,
user code in the constructor, finalizers and reads across control-flow joins
keep ordinary allocation. No object header crosses the standalone ABI.

A static CIL entry can call other statically resolved numeric methods, including
a helper marked `NoInlining`. Each by-value argument is an independent copy.
Inside the module, calls pass scalar lanes and return multiple SSA values.
On eligible SIMD targets a homogeneous group such as a `Vector3` can use a
vector register. The public C interface stays the same on scalar and SIMD
machines. Turn on `--target` at compile time for target-specific packing.
Portable bitcode and ARM9 or ARM11 with only VFP use scalar private signatures.

The optional Cargo feature `llvm-loop-simd` includes `llvm` and also packs
independent groups of three or four `f32` loop variables in standalone code.
It applies across frontends after scalar promotion. Pass a SIMD-capable
`--target` and choose `--llvm-opt speed` or `size`. The pass combines
parallel adds, subtracts and multiplies. It keeps reduction order, scalar
memory accesses and the public ABI intact. Loading three floats never
requires a fourth element. Neutral IR, `--llvm-opt none`, ARM9 and VFP-only
targets skip this pass. LLVM can still run its own vectorizer.
Build a C# compiler with this pass using
`cargo build -p lumen-cli --no-default-features --features cil,llvm-loop-simd`.

For a concrete example see [Physics.cs](../examples/console-gc/csharp/Physics.cs).
Its prediction function has the following public signature.

```c
void lumen_predict(const float *position, const float *velocity, float dt,
                   float *position_out);
```

Each pointer names three contiguous floats in X, Y, Z order. The CLI prints
`const {F32,F32,F32}*` for a by-value input and `out {F32,F32,F32}*` for
a result. The output buffer is last and may overlap a copied input. A
`ref` argument has no qualifier. It aliases the caller's storage, including
other references to the same storage. Pointers must be nonnull and valid for
the declared layout throughout the call. Use native byte order. The layout
must be dense, with 1 to 64 fields of type I32, I64, F32 or F64, including
fields of nested values. Avoid padding when matching mixed fields from C.
The exporter rejects managed references, pointer fields, overlapping
layouts, escaping byrefs, recursive calls and required managed initialization.
A private frame is limited to 16 KiB per method. Budget stack space for the
whole call chain.

Hosted LLVM code uses a guarded fast path for small numeric calls involving
structs and byrefs. It checks the current method object, available stack and
poll budget, argument tags and nonnull addresses before writing any user
storage. Only bounded graphs without callbacks, backedges or managed
references qualify. The managed caller retains the original roots and
handles GC polls, exceptions and loops. A cache entry includes the bodies and
layouts of the specialized callees, so editing a helper invalidates the caller.

Use a VM module for dynamic calls and managed objects. See the
[C# struct ABI test](../examples/console-gc/GAME.md#check-the-c-struct-abi), the
[CIL translator](languages/csharp.md#value-types-and-pointers-p1-2) and the
[dotnet/runtime test instructions](../crates/lumen-cil/tests/il/RUNTIME.md).

### Explicit parameters and records

An explicit C caller can supply `--llvm-params f64,f64` with
`--llvm-function`. The list describes the scalar arguments in source order.
The compiler checks arity and existing scalar guards. Unguarded JavaScript,
Python and Lua or Luau parameters can accept a double this way. This does
not infer fixed-width integers for dynamic arguments or change the language's
normal calling rules. The result still has to be provable from the body.

```sh
lumen-cli compile examples/console-gc/cases/advance.py --backend llvm --llvm-function lumen_move --llvm-params f64,f64 --emit llvm-ir -o move.ll
```

Use `--llvm-record speed,x` to bind the first explicit argument to a
writable C array of two doubles in that order. The optional `--llvm-params`
list then describes only the remaining arguments. The
[example function](../examples/console-gc/cases/record.js) has the C
signature `double lumen_integrate(double *fields)`. LLVM assigns the
target's pointer width. The function can read and write named doubles.
The compiler resolves names to array indices and rejects unknown fields,
reference stores, pointer returns and runtime callbacks.

```sh
lumen-cli compile examples/console-gc/cases/record.js --backend llvm --llvm-function lumen_integrate --llvm-record speed,x --emit llvm-ir -o record.ll
```

Add `--llvm-record-count 2` to borrow two arrays with a common layout.
It defaults to one. All record parameters come before the scalar arguments.
Pascal requires `var` parameters of the same record type. CIL requires
parameters of the same class. The [collision example](../examples/console-gc/game/drive.js)
exports `double lumen_collide(double *a, double *b, double dt)`.

```sh
lumen-cli compile examples/console-gc/game/drive.js --backend llvm --llvm-function lumen_collide --llvm-record speed,x --llvm-record-count 2 --llvm-params f64 --emit llvm-ir -o collision.ll
```

The caller must supply a live, writable array with one double per name
for each record argument. Passing the same array twice is allowed.
Use this contract only for plain data with no accessors, metamethods or
other observable property hooks. Hold a counted owner for each actor across
the call. End the borrows before polling the collector. No object header or
GC link is part of the array. See the [native caller](../examples/console-gc/game/check.c)
and [frontend requirements](../examples/console-gc/TESTING.md#borrow-a-managed-record).

For a complete example, [the console GC probe](../examples/console-gc/README.md)
links a [typed Luau update function](../examples/console-gc/move.luau) into a
freestanding Rust host. The host owns the entities and polls the collector.
The function receives two doubles and returns the updated position. To generate
portable bitcode for that function from the repository root, run

```sh
lumen-cli compile examples/console-gc/move.luau --backend llvm --llvm-function lumen_move --llvm-opt size -o move.bc
```

The C# method above supplies the same C ABI. Build its assembly, then run

```sh
lumen-cli compile Game.dll --backend llvm --llvm-function MathOps::lumen_move --llvm-opt size -o move.bc
```

Either input produces a standalone function that can be linked without its
language runtime. Floating-point comparisons retain their source language's
NaN behavior, including the unordered branch used by C# for this condition.

Clang can compile that same bitcode for the DS Lite and 3DS probe ABIs.
These commands use software floating point on ARM9 and VFPv2 on ARM11.

```sh
clang -Oz -c --target=armv5te-unknown-none-eabi -mcpu=arm946e-s -mfloat-abi=soft move.bc -o move-ds.o
clang -Oz -c --target=armv6k-unknown-none-eabihf -mcpu=mpcore -mfpu=vfpv2 -mfloat-abi=hard move.bc -o move-3ds.o
llvm-nm move-ds.o move-3ds.o
```

Clang can warn that it is overriding the module target triple. This is
expected for this target-neutral function. Link each object with a host
using the corresponding ABI. With Clang 22, `move-ds.o` needs the compiler
support routines `__aeabi_dadd` and `__aeabi_dcmpge`. The VFPv2 version has
no undefined symbols. Both export `double lumen_move(double, double)`.

## Embedding

`lumen_codegen::llvm::Module` accepts a shared `lumen_codegen::Function`.
Use `define` for each symbol, `optimize` for the module, then `bitcode`, `ir`,
`object` or `jit`. Set a target before optimization when the destination is
known. The producer owns the data layout assumptions in its SSA. At this
level, a direct import `N` names `lumen_import_N`, a symbolic address names
the slot `lumen_symbol_N` and a trap calls the non-returning `lumen_trap`.
Keep the JIT engine alive while using addresses from it.

`lumen_vm::bytecode::jit::llvm::Compiler` adapts VM prototypes to this API.
Use `add` or `tree` for ordinary prototypes. A frontend can use
`add_hosted` for guarded calls or `add_kernel` with a postorder list of
`Kernel` bodies for a closed native export. It supplies method identities,
typed layouts and storage operations. The shared translator checks the
control flow, argument types and memory extents. Call `finish` once. It lowers imports to
per-instance bindings, so helpers, inline caches and data pointers are supplied
by the running VM. `load_bitcode` and `load_library` install a trusted module
on the current thread. For a statically linked VM object the equivalent is

```rust
use lumen_vm::bytecode::jit::llvm::{load_native, NativeEntry};

unsafe extern "C" {
    static lumen_llvm_exports_v1: NativeEntry;
}

// SAFETY: this is the first row of the complete, null-terminated table
// from the trusted VM object linked into this executable for its lifetime.
unsafe { load_native(&raw const lumen_llvm_exports_v1)? };
```

Register the table on the execution thread before constructing the prototypes.
Prelinked code can run under `LUMEN_VM_JIT=aot-only`. A JIT compiler is still
needed for `--llvm` and `--llvm-bitcode`. VM modules use the Rust build's
layout, so cross-target output is available for standalone functions and
target-aware SSA producers only.
