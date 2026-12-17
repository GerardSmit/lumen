//! Floating-point conversions and comparison guards in the shared JIT.

#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

#[test]
fn float_conversion_selection_respects_hints_and_join_tags() {
    use lumen_cil::{extops::{self, conv}, value::{T_OBJ, T_R4, T_R8}, Runtime};
    use lumen_vm::bytecode::{jit::{ExtJit, ScalarOp}, Insn, Lang};
    let instruction = |source, flags, dst: u8| Insn {
        word: u32::from(extops::CONV) | u32::from(dst) << 8 | 1 << 16,
        aux: extops::with_kinds(flags, source, None),
        aux2: 0,
        len: 2,
    };
    let cast = |source, flags, dst| Runtime::jit_scalar(&instruction(source, flags, dst));
    assert!(matches!(cast(Some(T_R8), conv::R4, 2), Some(ScalarOp::FloatConvert { to_double: false })));
    assert!(matches!(cast(Some(T_R4), conv::R8, 2), Some(ScalarOp::FloatConvert { to_double: true })));
    assert!(matches!(cast(None, conv::R8, 1), Some(ScalarOp::FloatConvert { to_double: true })));
    assert!(matches!(Runtime::jit_ext(&instruction(None, conv::R8, 1)), ExtJit::ToNum { dst: 1, src: 1 }));
    assert!(cast(None, conv::R8, 2).is_none());
    assert!(cast(None, conv::R4, 1).is_none());
    assert!(cast(Some(T_OBJ), conv::R8, 1).is_none());
    assert!(cast(Some(T_R8), conv::R4 | conv::OVF, 2).is_none());
}

fn float_widths() -> Option<PathBuf> {
    static DLL: OnceLock<Option<PathBuf>> = OnceLock::new();
    DLL.get_or_init(|| {
        let dll = dotnet::build("cil-float-widths", r#"
using System;
using System.Runtime.CompilerServices;
class Widths {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static float Narrow(double x) => (float)x;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double Wide(float x) => x;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double ViaCall(double x) => x + 123.25;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static float Same32(float x) => x + 5.25f;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double Same64(double x) => x + 5.5;
    // Pass the bits to the conversion at runtime. CoreCLR can quiet a
    // signaling NaN when it folds a constant UInt32BitsToSingle in Main.
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool PreservesSingle(uint bits) =>
        BitConverter.SingleToUInt32Bits(Same32(BitConverter.UInt32BitsToSingle(bits))) == bits;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool PreservesDouble(ulong bits) =>
        BitConverter.DoubleToUInt64Bits(Same64(BitConverter.UInt64BitsToDouble(bits))) == bits;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double Choose(int takeWide, float x, double y) => x + y + takeWide + 123.25;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double Pair(int takeWide, float x, double y) => x + y + takeWide + 123.5;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double Loop(int takeWide, float x, double y) => x + y + takeWide + 123.75;
    static int Main() {
        if (Narrow(16777217.0) != 16777216f || Narrow(16777219.0) != 16777220f) return 1;
        if (ViaCall(-16777217.0) != -16777216.0) return 2;
        if (BitConverter.SingleToInt32Bits(Narrow(-0.0)) != int.MinValue) return 3;
        if (BitConverter.DoubleToInt64Bits(Wide(-0.0f)) != long.MinValue) return 4;
        if (Narrow(double.MaxValue) != float.PositiveInfinity || Narrow(-double.MaxValue) != float.NegativeInfinity) return 5;
        if (Narrow(Wide(float.Epsilon)) != float.Epsilon) return 6;
        float payload = BitConverter.UInt32BitsToSingle(0xffc12345u);
        if (BitConverter.SingleToUInt32Bits(Narrow(Wide(payload))) != 0xffc12345u) return 7;
        if (!PreservesSingle(0x7f801234u)) return 8;
        if (!PreservesDouble(0xfff0000000001234UL)) return 9;
        const double precise = 16777217.0;
        if (Choose(0, 0.25f, precise) != 0.25 || Choose(1, 0.25f, precise) != precise) return 10;
        if (Pair(0, 0.25f, precise) != 0.25 - precise || Pair(1, 0.25f, precise) != precise - 0.25) return 11;
        if (Loop(0, 0.25f, precise) != 0.25 || Loop(1, 0.25f, precise) != precise) return 12;
        return 0;
    }
}
"#)?;
        let mut patch = il::Fixture::new(&dll);
        let mut via = vec![0x02, 0x28]; // ldarg.0, call Narrow
        via.extend(patch.token("Widths", "Narrow"));
        via.push(0x6c); // conv.r8
        // Roslyn inserts the casts before a join. Use IL where the
        // promotion is implicit.
        for (name, mut code) in [
            ("ViaCall", via),
            ("Same32", vec![0x02, 0x6b]),
            ("Same64", vec![0x02, 0x6c]),
            // Return either a single or a double through the same label.
            ("Choose", vec![0x02, 0x2d, 3, 0x03, 0x2b, 1, 0x04]),
            // Both slots need widening, in opposite directions, before sub.
            ("Pair", vec![0x02, 0x2d, 4, 0x03, 0x04, 0x2b, 2, 0x04, 0x03, 0x59]),
            // Start the loop with x. On the backedge replace it with y
            // and clear the condition. The header must accept both widths.
            ("Loop", vec![0x03, 0x02, 0x2c, 7, 0x26, 0x04, 0x16, 0x10, 0, 0x2b, 0xf6]),
        ] {
            code.push(0x2a); // ret
            patch.replace("Widths", name, &code);
        }
        Some(patch.save("float-widths"))
    }).clone()
}

#[test]
fn float_widths_round_at_the_declared_boundary_and_merge_on_each_edge() {
    let Some(dll) = float_widths() else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}

#[cfg(feature = "llvm")]
#[test]
fn hosted_llvm_runs_float_conversions_and_mixed_width_branches() {
    use lumen_cil::{metadata::Universe, Runtime};
    use lumen_vm::bytecode::jit::{llvm, JitMode};

    if matches!(JitMode::from_env(), JitMode::Off | JitMode::AotOnly) {
        return;
    }
    let Some(dll) = float_widths() else { return };
    match llvm::enable() {
        Err(e) if e.starts_with("LLVM unavailable") => return,
        other => other.unwrap(),
    }
    // Both switches are thread-local. CIL requests the application's
    // methods on first entry when LLVM is enabled on this thread.
    llvm::set_stats(true);
    let code = Runtime::new(Universe::new()).run_assembly(&dll);
    let stats = llvm::stats().unwrap();
    llvm::set_stats(false);
    llvm::disable();
    assert_eq!(code, 0, "{stats:?}");
    assert!(stats.installed > 0 && stats.entries > 0, "{stats:?}");
}

#[cfg(feature = "llvm")]
#[test]
fn standalone_float_conversions_use_native_precision_changes_and_typed_joins() {
    use lumen_cil::{metadata::Universe, Runtime};
    use lumen_codegen::{llvm::Optimization, Signature, Type::{F32, F64, I32}};
    use lumen_vm::bytecode::jit::llvm::Compiler;

    let Some(dll) = float_widths() else { return };
    for name in ["Narrow", "Wide", "ViaCall", "Same32", "Same64", "Choose", "Pair", "Loop"] {
        let mut compiler = match Compiler::for_function(Optimization::Speed, name, None) {
            Err(e) if e.starts_with("LLVM unavailable") => return,
            other => other.unwrap(),
        };
        Runtime::new(Universe::new()).compile_llvm(&dll, &mut compiler).unwrap();
        let expected = match name {
            "Narrow" => Signature::new(vec![F64], vec![F32]),
            "Wide" => Signature::new(vec![F32], vec![F64]),
            "Same32" => Signature::new(vec![F32], vec![F32]),
            "Same64" | "ViaCall" => Signature::new(vec![F64], vec![F64]),
            _ => Signature::new(vec![I32, F32, F64], vec![F64]),
        };
        assert_eq!(compiler.exported, Some((name.to_owned(), expected)), "{:?}", compiler.skipped);
        let module = compiler.finish().unwrap_or_else(|e| panic!("{name}: {e}"));
        let ir = module.ir().unwrap();
        match name {
            "Wide" => assert!(ir.contains("fpext float"), "{ir}"),
            "Narrow" => assert!(ir.contains("fptrunc double"), "{ir}"),
            "Same32" | "Same64" => assert!(!ir.contains("fpext") && !ir.contains("fptrunc"), "{ir}"),
            _ => {}
        }
        let jit = module.jit().unwrap();
        let address = jit.address(name).unwrap();
        // SAFETY: Each C ABI signature below matches the declared static
        // method named by this arm. The engine outlives all calls.
        match name {
            "Narrow" => {
                let f: extern "C" fn(f64) -> f32 = unsafe { std::mem::transmute(address) };
                for x in [0.0, -0.0, f64::MAX, f64::MIN, 16777217.0, 16777219.0,
                    f32::from_bits(1) as f64, f64::from_bits(0xfff8_2468_a000_0000)] {
                    assert_eq!(f(x).to_bits(), (x as f32).to_bits(), "{x:?}");
                }
            }
            "Wide" => {
                let f: extern "C" fn(f32) -> f64 = unsafe { std::mem::transmute(address) };
                for x in [0.0, -0.0, f32::MAX, f32::INFINITY, f32::from_bits(1), f32::from_bits(0xffc1_2345)] {
                    assert_eq!(f(x).to_bits(), (x as f64).to_bits(), "{x:?}");
                }
            }
            "ViaCall" | "Same64" => {
                let f: extern "C" fn(f64) -> f64 = unsafe { std::mem::transmute(address) };
                if name == "ViaCall" {
                    assert_eq!(f(16777217.0), 16777216.0);
                    assert_eq!(f(-0.0).to_bits(), (-0.0f64).to_bits());
                } else {
                    let bits = 0xfff0_0000_0000_1234;
                    assert_eq!(f(f64::from_bits(bits)).to_bits(), bits);
                }
            }
            "Same32" => {
                let f: extern "C" fn(f32) -> f32 = unsafe { std::mem::transmute(address) };
                let bits = 0x7f80_1234;
                assert_eq!(f(f32::from_bits(bits)).to_bits(), bits);
            }
            _ => {
                let f: extern "C" fn(i32, f32, f64) -> f64 = unsafe { std::mem::transmute(address) };
                let y = 16777217.0;
                assert_eq!(f(0, 0.25, y), if name == "Pair" { 0.25 - y } else { 0.25 });
                assert_eq!(f(1, 0.25, y), if name == "Pair" { y - 0.25 } else { y });
            }
        }
    }
}

#[test]
fn single_precision_conversions_and_unordered_comparisons() {
    let Some(dll) = dotnet::build("cil-scalar", r#"
using System;
class P {
    static int Compare(float a, float b) {
        int mask = 0;
        if (a == b) mask |= 1;
        if (a != b) mask |= 2;
        if (a <  b) mask |= 4;
        if (a <= b) mask |= 8;
        if (a >  b) mask |= 16;
        if (a >= b) mask |= 32;
        return mask;
    }
    static int Signed(float x) => (int)x;
    static uint Unsigned(float x) => (uint)x;
    static float Round(int i) => (float)i;
    static int Checked(float x) => checked((int)x);
    static int Main() {
        if (Compare(float.NaN, 1) != 2 || Compare(1, float.NaN) != 2) return 1;
        if (Compare(+0f, -0f) != 41 || Compare(1, 2) != 14 || Compare(2, 1) != 50) return 2;
        if (Signed(-3.75f) != -3 || Signed(3.75f) != 3 || Signed(float.NaN) != 0) return 3;
        if (Signed(float.PositiveInfinity) != int.MaxValue || Signed(float.NegativeInfinity) != int.MinValue) return 4;
        if (Unsigned(-1) != 0 || Unsigned(float.PositiveInfinity) != uint.MaxValue || Unsigned(float.NaN) != 0) return 5;
        if (Round(16777217) != 16777216f || Round(-16777219) != -16777220f) return 6;
        try { Checked(float.NaN); return 7; } catch (OverflowException) {}
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}

#[test]
fn double_precision_ordered_and_unordered_comparisons() {
    let Some(dll) = dotnet::build("cil-scalar", r#"
class P {
    static int Compare(double x, double y) {
        int mask = 0;
        if (x == y) mask |= 1;
        if (x != y) mask |= 2;
        if (x <  y) mask |= 4;
        if (x <= y) mask |= 8;
        if (x >  y) mask |= 16;
        if (x >= y) mask |= 32;
        return mask;
    }
    static bool AtMost(double x, double y) => x <= y;
    static int Main() {
        if (Compare(double.NaN, 1) != 2 || Compare(1, double.NaN) != 2) return 1;
        if (Compare(+0d, -0d) != 41 || Compare(1, 2) != 14 || Compare(2, 1) != 50) return 2;
        if (Compare(1.0, 1.0 + 1e-12) != 14) return 3;
        if (AtMost(double.NaN, 1) || AtMost(1, double.NaN) || !AtMost(1, 1)) return 4;
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}
