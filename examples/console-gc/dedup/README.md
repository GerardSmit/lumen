# DS code and data sharing probe

## MergeFunctions comparison

Use the same CLI and Python dependencies as below, a .NET SDK, and an
`opt` matching the LLVM version selected by `LUMEN_LLVM_LIB`. No Rust
rebuild or CIL rlib is needed for this comparison.

```sh
for stage in console-emitter after-target; do
  python3 -B examples/console-gc/mergefunc.py --lumen "$CLI" --opt opt-19 \
    --linker ld.lld-18 --"$stage" --out "target/dedup-ds/$stage"
done
```

Omit both stage flags and supply `--llc llc-19` for direct object emission
with function sections. Each output directory gets a `mergefunc.json`.
Compare `original_base` and `original_merge` with `late_base` and `late_merge`.
Late means deferring generated section names during comparison. The stage
flag separately controls the position relative to target optimization.
The private handwritten control ensures the pass actually ran. All live
public entry addresses must stay distinct. The object checks and ARM CPU
runs do not test physical hardware or whole-program memory consumption.

## Linker comparison

Run from the repository root on Linux or WSL with the [CPU test
dependencies](../README.md), a .NET SDK, LLD and the Rust toolchain used for
the existing Lumen build. Select a CLI with CIL, Pascal, JS and LLVM exports
and its matching CIL library from the same target directory. Set
`LUMEN_LLVM_LIB` if needed. The bitcode producer must be compatible with
llvmlite. The probe builds only its small fixtures and reuses the Lumen build.

```sh
python3 -B examples/console-gc/dedup.py --lumen "$CLI" --cil-rlib "$RLIB" \
  --linker ld.lld-18 --out target/dedup-ds
```

For JavaScript and TypeScript alone use a CLI with JS, typed and LLVM
support. This path requires neither Rust nor the .NET SDK.

```sh
python3 -B examples/console-gc/dedup.py --scripts-only --lumen "$CLI" \
  --linker ld.lld-18 --out target/dedup-ds
```

The script probe writes `scripts.json`. It links JS and TS together and
compares addresses for two negations and one identity per language. Each
link checks six inputs per live function, including both signs of zero and
infinity. One additional export per language must disappear at link time.
The UTF-8 probe runs separately for each frontend. These measurements cover
standalone numeric exports and borrowed literals, not hosted JS function
objects, module caching, or cross-module string interning.

Inspect `report.json` for the CIL/Pascal run. Normal mode checks behavior and records missing
optimizations. Add `--strict` to return 1 for reported gaps as well.
Unexpected compiler failures, missing controls and wrong guest results fail
either mode. A rejected input cannot establish whether sharing works.

* The host check loads the same image twice in the default CIL universe.
  It separately observes assembly identity and whether the second allocation
  was released before the second load returned. This measures host behavior.
* Each Lumen optimization level uses the console harness's DS object emitter.
  The LLVM pipeline uses speed for fast, balanced and speed, and size for size.
  LLD retains eight named roots. A ninth unreferenced export must be present
  in the object and absent after section garbage collection.
* Each link executes four inputs per live export on an ARM946E-S CPU model.
  Symbol addresses distinguish separate entry points from folded ones.
  The unequal method must remain separate. Wrappers can still share internal
  code. The C# and Pascal pair is a double identity function.
* Compare default linking with safe and aggressive identical code folding.
  The latter is a diagnostic control. It can change observable function
  identity. Never infer that it is safe for arbitrary programs.
* Sizes sum file-backed allocated ELF sections, excluding padding between
  sections, BSS, SDK, stacks and heap. Integer counts are literal byte
  patterns. The UTF-8 test checks the object and three live calls in IR.
  Absence of the two unused input markers alone cannot prove general metadata
  trimming. The additional size-profile exports check eligibility for generic
  sharing, array pooling and reflection. Compilation alone cannot demonstrate
  shared dictionaries, type descriptors or managed string interning.
