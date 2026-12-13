# SIMD: what .NET does, and what Lumen takes from it

Sources: `D:\Sources\runtimelab` (branch `feature/NativeAOT-LLVM`). J = `src/coreclr/jit`,
CL = `src/libraries/System.Private.CoreLib/src`. See also [opts-simd-tiering.md](opts-simd-tiering.md)
for the RyuJIT intrinsic-table model.

## RyuJIT's SIMD model

- **Types.** `TYP_SIMD8/12/16/32/64` are value types of the IR, separate from the lane ("base")
  type, which lives on the node (`GenTreeHWIntrinsic::GetSimdBaseType`). `Vector2`/`Vector3` are
  `TYP_SIMD8`/`TYP_SIMD12`; their APIs are implemented over `Vector128<float>`, so most of their
  operations widen to `TYP_SIMD16` and narrow back.
- **One node kind.** Every vector operation is a `GT_HWINTRINSIC` with a `NamedIntrinsic` id.
  Cross-platform APIs (`Vector128.Add`, `Vector128.Dot`, `ExtractMostSignificantBits`, ...) are
  imported as ISA-neutral `NI_Vector_*` ids and rewritten to ISA-specific ids
  (`NI_X86Base_*`, `NI_AdvSimd_*`, `NI_PackedSimd_*`) in importation (`gtNewSimd*Node`) or
  lowering. Vector constants are `GT_CNS_VEC` (16..64 bytes inline).
- **Table-driven lowering.** `hwintrinsiclist{xarch,arm64,wasm}.h` give, per intrinsic and lane
  type, the instruction, the category and flags (commutative, RMW, special-lowering,
  special-codegen, returns-mask). Most rows go through generic codegen
  (`genHWIntrinsic_R_R_RM`); special rows (shuffles, dot product, min/max NaN fixups) have
  handwritten lowering.
- **Lowering patterns worth copying** (J`lowerxarch.cpp`):
  - `Dot` for `float`: SSE4.1 `dpps` with an immediate lane mask (`0xFF`, `0x71` for Vector3),
    otherwise multiply + shuffles + adds (`LowerHWIntrinsicDot`). The scalar result is
    broadcast to all lanes so CSE keeps working, then `ToScalar` reads lane 0.
  - `Vector3` loads/stores (J`simdcodegenxarch.cpp`): an 8-byte `movsd` plus a 4-byte
    `insertps` (load) or `extractps` (store); never a 16-byte access, which could cross into an
    unmapped page.
  - Comparisons produce per-lane masks; `ConditionalSelect` is `and/andn/or` (SSE2) or
    `blendv` (SSE4.1); `== Zero`/`!= Zero` become `ptest` (SSE4.1) or `pmovmskb`.
  - Float `Min`/`Max` need fixups for NaN and `-0.0` because `minps`/`maxps` are not IEEE
    `minimum`/`maximum`.
- **ISA fallback.** The JIT asks `compOpportunisticallyDependsOn(isa)`; when the ISA is missing
  the intrinsic is either lowered with a longer SSE2 sequence or not expanded at all, and the
  managed software fallback (`Vector128<T>` written over scalar fields) runs. `IsSupported` and
  `Vector128.IsHardwareAccelerated` fold to constants, so library code is written as
  `if (Avx2.IsSupported) ... else if (Sse2.IsSupported) ... else if (AdvSimd...) ... else if
  (PackedSimd.IsSupported) ... else scalar` and the dead arms disappear.
- **Registers.** Vectors share the floating-point register file (`RBM_ALLFLOAT`). LSRA treats
  them like doubles, except across calls: on Windows x64 `xmm6-15` are callee-saved in full; on
  SysV x64 none are; on ARM64 only the low 64 bits of `v8-v15` are callee-saved. A 128-bit
  (ARM64) or 256-bit (x64) vector live across a call either gets a caller-saved register and is
  spilled, or LSRA inserts `GT_UPPER_VECTOR_SAVE/RESTORE` around the call
  (`FEATURE_PARTIAL_SIMD_CALLEE_SAVE`).

## WASM in NativeAOT-LLVM

- **Backend.** J`llvmsimd.cpp`. `TYP_SIMD16` values are LLVM `<16 x i8>` and bitcast to
  `<N x T>` per operation; with the `simd128` target feature LLVM selects wasm `v128`
  instructions. `Vector2`/`Vector3` are `<8 x i8>`/`<12 x i8>` and resized to 16 bytes for
  operations (`buildSimdResize`). Vector loads and stores are emitted with alignment 1 (wasm has
  no alignment requirement and managed memory does not guarantee it).
- **Mapping.** Generic LLVM IR where LLVM picks the right wasm op (add, mul, compares, shuffles,
  splat, extract/replace lane); `llvm.wasm.*` intrinsics for what has no generic form: pairwise
  add, narrowing (`ConvertNarrowingSaturate*`), Q15 multiply, rounding average, `bitmask`
  (`ExtractMostSignificantBits`), `any_true`/`all_true` and `swizzle`.
- **Feature detection is compile-time.** `WasmEnableSIMD=true` adds `simd128` to
  `IlcInstructionSet` and passes `-msimd128` to the C compiler and linker
  (`src/coreclr/nativeaot/BuildIntegration/Microsoft.NETCore.Native.targets`). Without it,
  `ILLink.Substitutions.NoWasmIntrinsics.xml` stubs `PackedSimd.IsSupported` to `false`, the
  JIT reports `Vector128.IsHardwareAccelerated == false`, and every library routine takes its
  scalar arm. There is no runtime dispatch: a module either contains `v128` or it does not, and an
  engine without SIMD fails to validate a module that does. Hosts that must support such engines
  ship two builds and pick one with a `WebAssembly.validate` probe.

## Where .NET's libraries win with SIMD

All in CL; each has `Vector512/256/128` arms plus `PackedSimd` where the generic API does not map
well.

| Routine | Technique | Lumen counterpart |
|---|---|---|
| `SpanHelpers.IndexOf/IndexOfAny` (`SpanHelpers.T.cs`, `SpanHelpers.Packed.cs`) | splat needle, `==`, `!= Zero` to detect, `ExtractMostSignificantBits` + `tzcnt` to locate; overlapping last vector instead of a scalar tail; UTF-16 searches pack two vectors to bytes first | `search` (memchr crate), `scan::utf16_find` |
| `SequenceEqual` | 2 vectors per iteration, overlapping tail | `scan::common_prefix`, `bytes_equal` |
| `Ascii.Utility` (`GetIndexOfFirstNonAsciiByte`, `NarrowUtf16ToAscii`, `WidenAsciiToUtf16`) | OR blocks together, test high bits once per 2-4 vectors; narrow with saturating pack (`PackedSimd.ConvertNarrowingSaturateUnsigned` on wasm, `UnzipEven` on ARM64) | `scan::utf16_to_ascii`, `latin1_to_utf16`, `utf16_is_ascii` |
| `Utf8Utility.Transcoding/Validation` | ASCII vector fast path, then 2-byte and 3-byte lane patterns; drop to scalar for mixed blocks | `scan::utf8_bmp_prefix`, `utf16_bmp_prefix`, UTF-8 validation |
| `Base64EncoderHelper`/`DecoderHelper` | `Vector128Decode`: shuffle-based lookup (`pshufb`, `TBL`, `PackedSimd.Swizzle` with a `& 0x8F` mask) and multiply-add packing, 16 output bytes per step | `codec::base64_*` |
| `HexConverter` | nibble lookup with shuffle | `codec::hex_*` |
| `SearchValues` (`IndexOfAnyAsciiSearcher`, Teddy) | nibble bitmap lookups with shuffles | regex literal / class prefix search |

Lessons for Lumen:

1. The biggest and cheapest wins are in the runtime's own byte/UTF-16 loops, not in JIT code:
   they run on every target, including wasm.
2. Detect "any lane hit" with a cheap reduction first, locate with a bitmask only on a hit
   (`v128.any_true` then `i8x16.bitmask` on wasm; `umaxv` on NEON, where a movemask is
   expensive).
3. On wasm, SIMD is a build-time decision. Build with `+simd128`; keep scalar code paths compiled
   for the other build.
4. For a JIT IR, a single vector value type plus lane-typed ops, a table of
   op x ISA → instruction, special lowering only for the irregular ops, and the float register
   file for allocation, is enough. Treat 12-byte vectors as 16-byte values whose top lane is
   ignored, and load/store them with 8+4-byte accesses only when the 16-byte access could fault.

## Lumen status (December 2026)

Before this work: `lumen-common::scan` had SSE2 and NEON paths but no wasm path, and the wasm
build did not enable `simd128` (so `memchr` also ran scalar there); `lumen-codegen` had a `V128`
type with i32x4/f64x2/bitwise ops; the shared JIT emitted no vector code.

Now:

- **Natives.** The wasm build enables `simd128`. Every `scan` routine has a simd128 path;
  `utf::from_utf8` validates with `simdutf8`; JSON parse/stringify skip plain runs with the scan
  kernels; `clr_text` and `clr_span` (C#) go through the same kernels. Mixed blocks in the
  transcoders take their ASCII prefix and then a scalar window that doubles while the vectors keep
  failing (otherwise Latin-1-heavy text was slower than scalar on wasm).
- **IR.** One `V128` value type; lane-typed ops (`VectorOp`, `Lane`), `Vconst`, `Vsplat`,
  `Vextract`; `MemKind::V128` loads/stores (unaligned everywhere). x64 lowers to SSE2 (SSE4.1
  when present), aarch64 to NEON, wasm to simd128; arm32 rejects vectors (the function stays
  interpreted).
- **Shared JIT.** `JitSpec::vector` describes a language's inline float vector (tag, which
  `f32` lanes of the 16-byte value hold components, which operators are lane-wise or scaled by a
  number). Arithmetic on such values compiles to SIMD with an inline tag check; anything else
  falls back to the generic helper. Luau's `vector` uses it.

### Mapping .NET's `Vector128<T>` (and `Vector2/3/4`) onto the IR

C# (and any language with a portable vector API) maps onto the same IR:

| `Vector128` API | IR |
|---|---|
| `Add/Subtract/Multiply/Divide/Min/Max` | `VectorOp::{I32x4,F32x4,F64x2}*` by `T` |
| `Equals/LessThan` (per-lane masks) | `*Eq`, `*Lt` (`GreaterThan` swaps operands) |
| `BitwiseAnd/Or/Xor/AndNot` | `And`, `Or`, `Xor`, `AndNot` (lane-agnostic) |
| `ConditionalSelect` | `FunctionBuilder::vector_select` |
| `Create(x)` / `GetElement(i)` | `Vsplat` / `Vextract` |
| `Zero` / `AllBitsSet` / constants | `Vzero` / `Vconst` |
| `Load/Store(Unsafe)` | `MemKind::V128` |
| `Vector3` (12 bytes) | a `V128` whose lane 3 is ignored; load/store as 8+4 bytes where a 16-byte access could cross into unmapped memory (RyuJIT's `SIMD12`) |

Not there yet, in the order C# maths and CoreLib need them: `I8x16`/`I16x8`/`I64x2` lanes,
`Neg/Abs/Sqrt` (today `Xor`/`And` with sign masks), `Vreplace` (WithElement), shuffles
(`Shuffle`, and the fixed ones `Dot`/`Sum` lower to), `bitmask`/`any_true`
(`ExtractMostSignificantBits`, `== Zero`), narrowing/widening. Each new op needs an x64, aarch64
and wasm row plus an `eval` definition; the tests in `lumen-codegen/src/tests.rs` run every op
through the IR interpreter, on the x64 host, and as wasm in Node.
