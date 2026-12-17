//! Numeric, managed-pointer and indirect-call cases from the CIL boundary.
#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use cildec::{OpCode, Operand};
use lumen_cil::metadata::{IlBody, Universe};
use lumen_vm::bytecode::Op;
use std::{path::Path, time::Duration};

fn exercise(dll: &Path) {
    for &mode in dotnet::MODES {
        let run = dotnet::run(dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

fn replace_with_ret(patch: &mut il::Fixture, name: &str, mut code: Vec<u8>) {
    code.push(0x2a); // ret
    patch.replace("Program", name, &code);
}

#[test]
fn unsafe_unbox_roots_the_owner_and_bitcast_preserves_payloads() {
    let Some(dll) = dotnet::build("cil-unsafe-values", r#"
using System;
using System.Runtime.CompilerServices;
struct Pair { public long N; public object Tag; }
struct Named { public long Value; public object Label; }
struct Bits { public uint X; }
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Borrow(object b) => ref Unsafe.Unbox<int>(b);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref Pair Create() => ref Unsafe.Unbox<Pair>(new Pair { N = 5, Tag = new int[] { 37 } });
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Collect() {
        GC.Collect();
        GC.WaitForPendingFinalizers();
        GC.Collect();
    }
    static int Main() {
        object original = 10;
        ref int n = ref Borrow(original);
        n += 7;
        if ((int)original != 17) return 1;
        original = 99;
        ref Pair p = ref Create();
        Collect();
        if (n != 17 || (int)original != 99 || p.N != 5 || ((int[])p.Tag)[0] != 37) return 2;
        p.N = 20;
        Named snapshot = Unsafe.BitCast<Pair, Named>(p);
        p.Tag = new object();
        Collect();
        if (snapshot.Value != 20 || ((int[])snapshot.Label)[0] != 37) return 3;
        try { Unsafe.Unbox<long>(original) = 1; return 4; } catch (InvalidCastException) {}
        try { Unsafe.Unbox<int>(null!) = 2; return 5; } catch (NullReferenceException) {}
        try { Unsafe.BitCast<int, long>(-1); return 6; } catch (NotSupportedException) {}
        try { Unsafe.BitCast<string, string>("a"); return 7; } catch (NotSupportedException) {}
        if (Unsafe.BitCast<int?, uint?>(-1) != uint.MaxValue || Unsafe.BitCast<long?, ulong?>(null).HasValue) return 8;
        if (Unsafe.BitCast<sbyte, byte>(-1) != 255 || Unsafe.BitCast<ushort, short>(65535) != -1) return 9;
        var bits = Unsafe.BitCast<float, Bits>(-0.0f);
        if (bits.X != 0x80000000u || Unsafe.BitCast<Bits, float>(bits) != 0.0f) return 10;
        double nan = Unsafe.BitCast<ulong, double>(0xfff8000012345678UL);
        if (Unsafe.BitCast<double, ulong>(nan) != 0xfff8000012345678UL) return 11;
        if (IntPtr.Size == 8 && Unsafe.BitCast<nint, long>(Unsafe.BitCast<double, nint>(-0.0)) != long.MinValue) return 12;
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    exercise(&dll);
}

#[test]
fn bitcast_observes_declared_widths_when_il_omits_argument_conversions() {
    // Roslyn inserts explicit casts that the CLI also allows a caller to
    // leave implicit. Keep Roslyn's closed generic tokens, remove the casts
    // and run those same bodies on CoreCLR and the supported Lumen tiers.
    let Some(dll) = dotnet::build("cil-implicit-bitcast", r#"
using System;
using System.Runtime.CompilerServices;
struct Word { public uint Bits; }
unsafe class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static T Id<T>(T x) => x;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int ReadSingle(float x) => Unsafe.BitCast<float, int>(x);
    static long U8(sbyte* p) => Unsafe.BitCast<byte, byte>((byte)*p);
    static long I8(byte* p) => Unsafe.BitCast<sbyte, sbyte>((sbyte)*p);
    static long U16(short* p) => Unsafe.BitCast<ushort, ushort>((ushort)*p);
    static long I16(ushort* p) => Unsafe.BitCast<short, short>((short)*p);
    static int SingleBits(double x) => Unsafe.BitCast<float, int>((float)x);
    static long DoubleBits(float x) => Unsafe.BitCast<double, long>(x);
    static int AfterDouble(double x) => Unsafe.BitCast<float, int>((float)Id(x));
    static long AfterSingle(float x) => Unsafe.BitCast<double, long>(Id(x));
    static int ViaParameter(double x) => ReadSingle((float)x);
    static long ViaGeneric(float x) => Unsafe.BitCast<double, long>(Id<double>(x));
    static int ViaIndirect(double x) {
        delegate* managed<float, int> read = &ReadSingle;
        return read((float)x);
    }
    static int Converter(double x) => BitConverter.SingleToInt32Bits((float)x);
    static long WideConverter(float x) => BitConverter.DoubleToInt64Bits(x);
    static Word ToStruct(double x) => Unsafe.BitCast<float, Word>((float)x);
    static double SameWidth(double x) => Unsafe.BitCast<float, float>((float)x);
    static float Max(double x, double y) => MathF.Max((float)x, (float)y);
    static float Int32Arg(nint x) => Unsafe.BitCast<int, float>(Id<int>((int)x));
    static double NativeBits(nint x) => Unsafe.BitCast<long, double>(x);
    static double NativeConverter(nint x) => BitConverter.Int64BitsToDouble(x);
    static long SignExtend(int x) => Unsafe.BitCast<long, long>(x);
    static int LowWord(long x) => Id<int>((int)x);
    static int Main() {
        int minusOne = -1;
        if (U8((sbyte*)&minusOne) != 255 || I8((byte*)&minusOne) != -1) return 1;
        if (U16((short*)&minusOne) != 65535 || I16((ushort*)&minusOne) != -1) return 2;
        if (SingleBits(1.0) != 0x3f800000 || AfterDouble(1.0) != 0x3f800000) return 3;
        if (DoubleBits(1.0f) != 0x3ff0000000000000L || AfterSingle(1.0f) != 0x3ff0000000000000L) return 4;
        if (ViaParameter(-0.0) != int.MinValue || ViaGeneric(-0.0f) != long.MinValue) return 5;
        if (Converter(1.0) != 0x3f800000 || WideConverter(1.0f) != 0x3ff0000000000000L) return 6;
        if (ToStruct(-0.0).Bits != 0x80000000u || SameWidth(16777217.0) != 16777216.0) return 7;
        if (Max(16777217.0, -42.0) != 16777216.0f || Max(0, 3.75) != 3.75f) return 8;
        if (Int32Arg(unchecked((nint)0x123456783f800000L)) != 1.0f) return 9;
        if (ViaIndirect(-0.0) != int.MinValue || ViaIndirect(1.0) != 0x3f800000) return 10;
        if (IntPtr.Size == 8) {
            nint bits = unchecked((nint)0x3ff0000000000000L);
            if (NativeBits(bits) != 1.0 || NativeConverter(bits) != 1.0) return 11;
            if (SignExtend(-1) != -1L || LowWord(0x1234567880000000L) != int.MinValue) return 12;
        }
        return 0;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    // Select the load's signedness independently of the generic source
    // type, as in dotnet/runtime's JIT/Intrinsics/BitCast.il.
    for (name, load, widen) in [
        ("U8", 0x46, 0x6e), ("I8", 0x47, 0x6a),
        ("U16", 0x48, 0x6e), ("I16", 0x49, 0x6a),
    ] {
        let body = IlBody::decode(&patch.asm, patch.method("Program", name)).unwrap().unwrap();
        let call = body.insns.iter().find(|f| f.instruction.opcode == OpCode::Call).unwrap();
        let Operand::Method(token) = call.instruction.operand else { panic!("missing BitCast token") };
        let mut code = vec![0x02, load, 0x28]; // ldarg.0, ldind.*, call
        code.extend(token.value().to_le_bytes());
        code.push(widen); // conv.i8 or conv.u8
        replace_with_ret(&mut patch, name, code);
    }
    for name in [
        "SingleBits", "DoubleBits", "AfterDouble", "AfterSingle", "ViaParameter", "ViaGeneric", "ViaIndirect",
        "Converter", "WideConverter", "ToStruct", "SameWidth", "Max", "Int32Arg",
        "NativeBits", "NativeConverter", "SignExtend", "LowWord",
    ] {
        let method = patch.method("Program", name);
        let start = patch.offset(patch.asm.method_body(method).unwrap().unwrap().code);
        let body = IlBody::decode(&patch.asm, method).unwrap().unwrap();
        for ins in &body.insns {
            if matches!(ins.instruction.opcode, OpCode::ConvR4 | OpCode::ConvR8 | OpCode::ConvI4 | OpCode::ConvI8) {
                patch.image[start + ins.instruction.offset as usize] = 0; // nop
            }
        }
    }
    let dll = patch.save("implicit-bitcast");
    dotnet::assert_reference(&dll);
    exercise(&dll);
}

#[test]
fn numeric_stack_joins_widen_both_forward_edges_and_loop_backedges() {
    let Some(dll) = dotnet::build("cil-stack-joins", r#"
using System;
using System.Runtime.CompilerServices;
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static nint Pick(bool a, int x, int y) => a ? x * 19 + y * 31 : y * 29 - x * 13;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double Real(bool a, float x, double y) => a ? x * 19 + y * 31 : y * 29 - x * 13;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static nint Loop(int n) => n * 19 + n * 31 + n * 41 - n * 67 + n * 89 + n * 1234;
    static int Main() {
        for (int i = 0; i < 80; ++i) {
            if (Pick(true, -107, 9) != -7 || Pick(false, 91, -102) != -2) return 1;
            if (IntPtr.Size == 8 && (long)Pick(false, 0, int.MaxValue) != 2147483747L) return 2;
            if (Real(true, 1.25f, -23.5) != 1.25 || Real(false, 1.25f, -23.5) != -23.5) return 3;
            if (BitConverter.DoubleToInt64Bits(Real(true, -0.0f, 1)) != long.MinValue) return 4;
            if (IntPtr.Size == 8 && (long)Loop(3) != 2147483649L) return 5;
        }
        return 0;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    // Pick joins native int with int32, then adds 100 at native width.
    replace_with_ret(&mut patch, "Pick", vec![0x02, 0x2c, 4, 0x03, 0xd3, 0x2b, 1, 0x04, 0x1f, 100, 0x58]);
    // The corresponding floating stack type is F, consumed as a double.
    replace_with_ret(&mut patch, "Real", vec![0x02, 0x2c, 3, 0x03, 0x2b, 1, 0x04]);
    // The first input is int32, the backedge reaches the loop as native int.
    replace_with_ret(&mut patch, "Loop", vec![
        0x20, 0xfe, 0xff, 0xff, 0x7f, 0x2b, 0,
        0x02, 0x2c, 10, 0x17, 0x58, 0xd3,
        0x02, 0x17, 0x59, 0x10, 0, 0x2b, 0xf3,
    ]);
    // The placeholder methods above intentionally produce different results.
    // A second fixture with the same label must not replace the patched DLL
    // or make CoreCLR resolve the original by its manifest name.
    let patched = patch.save("stack-joins");
    let other = il::Fixture::new(&dll).save("stack-joins");
    assert_eq!(patched.file_name(), dll.file_name());
    assert_ne!(patched.parent(), dll.parent());
    assert_ne!(patched.parent(), other.parent());
    assert!(!patched.with_extension("deps.json").exists());
    assert_eq!(
        std::fs::read(patched.with_extension("runtimeconfig.json")).unwrap(),
        std::fs::read(dll.with_extension("runtimeconfig.json")).unwrap()
    );
    dotnet::assert_reference(&patched);
    exercise(&patched);
}

#[test]
fn same_width_float_stores_keep_signaling_nan_bits() {
    let Some(dll) = dotnet::build("cil-bitcast-payload", r#"
using System;
using System.Runtime.CompilerServices;
struct Word { public uint Bits; }
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Check(uint bits) {
        float sample = Unsafe.BitCast<uint, float>(bits);
        if (Unsafe.BitCast<float, Word>(sample).Bits != bits) return false;
        var buffer = new byte[5];
        Unsafe.WriteUnaligned(ref buffer[1], sample);
        if (Unsafe.ReadUnaligned<uint>(ref buffer[1]) != bits) return false;
        var array = new float[] { sample };
        return BitConverter.SingleToUInt32Bits(array[0]) == bits;
    }
    static int Main() => Check(0x7f801234u) && Check(0xff801235u) &&
        Check(0x7fc04321u) && Check(0x80000000u) && Check(1) ? 0 : 1;
}
"#) else { return };
    dotnet::assert_reference(&dll);
    exercise(&dll);
}

#[test]
fn type_memory_remains_aligned_and_live_across_calls_and_gc() {
    let Some(dll) = dotnet::build("cil-type-memory", r#"
using System;
using System.Runtime.CompilerServices;
unsafe class Program {
    static int Main() {
        var owner = typeof(Program);
        byte* one = (byte*)RuntimeHelpers.AllocateTypeAssociatedMemory(owner, 1);
        byte* p = (byte*)RuntimeHelpers.AllocateTypeAssociatedMemory(owner, 97, 64);
        if (p == null || one == null || ((nuint)p & 63) != 0) return 1;
        *one = 11;
        p[0] = 14; p[96] = 17;
        for (int i = 0; i < 32; ++i)
            RuntimeHelpers.AllocateTypeAssociatedMemory(typeof(int[]), i);
        GC.Collect();
        if (p[0] + p[96] + *one != 42) return 2;
        try { RuntimeHelpers.AllocateTypeAssociatedMemory(owner, 2, 3); return 3; } catch (ArgumentException) {}
        try { RuntimeHelpers.AllocateTypeAssociatedMemory(owner, -1); return 4; } catch (ArgumentOutOfRangeException) {}
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    exercise(&dll);
}

#[test]
fn localloc_requires_a_single_size_and_cannot_run_in_handlers() {
    let Some(dll) = dotnet::build("cil-stack-verify", r#"
using System;
using System.Runtime.CompilerServices;
unsafe class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Small(int n) => Console.WriteLine(n * n + 100001);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Large(int n) => Console.WriteLine(n * n + 100002);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Dynamic(int n) => Console.WriteLine(n * n + 100003);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void ValidWide(long n) => Console.WriteLine(n * n + 100004);
    static bool Marker(int n) => n != 0;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void InCatch(int n) {
        try { throw new Exception(); } catch (Exception) { Marker(n); }
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void InFilter(int n) {
        try { throw new Exception(); } catch (Exception) when (Marker(n)) {}
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void InFinally(int n) {
        try { if (n < 0) throw new Exception(); } finally { Marker(n); }
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Valid(int n) {
        try {
            byte* a = stackalloc byte[n];
            byte* b = stackalloc byte[n];
            if (n == 0) return a == null && b == null;
            a[0] = 11;
            b[0] = 31;
            return a[0] + b[0] == 42;
        } catch (Exception) { return false; }
    }
    static int Main() {
        try { Small(4); return 1; } catch (InvalidProgramException) {}
        try { Large(16384); return 2; } catch (InvalidProgramException) {}
        try { Dynamic(17); return 3; } catch (InvalidProgramException) {}
        try { Dynamic(0); return 4; } catch (InvalidProgramException) {}
        try { InCatch(4); return 5; } catch (InvalidProgramException) {}
        try { InFilter(4); return 6; } catch (InvalidProgramException) {}
        try { InFinally(4); return 7; } catch (InvalidProgramException) {}
        if (IntPtr.Size == 8) ValidWide(32);
        return Valid(0) && Valid(4) && Valid(16384) ? 0 : 8;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    replace_with_ret(&mut patch, "ValidWide", vec![0x02, 0xfe, 0x0f, 0x26]); // ldarg.0, localloc, pop
    for (name, mut code) in [
        ("Small", vec![0x1a]),                         // ldc.i4.4
        ("Large", vec![0x20, 0x00, 0x40, 0x00, 0x00]), // ldc.i4 16384
        ("Dynamic", vec![0x02]),                       // ldarg.0
    ] {
        // The extra operand would be consumed by the second allocation,
        // leaving a balanced stack on return. The first is still invalid.
        code.extend([0x25, 0xfe, 0x0f, 0x26, 0xfe, 0x0f, 0x26]); // dup, localloc, pop, localloc, pop
        replace_with_ret(&mut patch, name, code);
    }
    for name in ["InCatch", "InFilter", "InFinally"] {
        let method = patch.method("Program", name);
        let start = patch.offset(patch.asm.method_body(method).unwrap().unwrap().code);
        let body = IlBody::decode(&patch.asm, method).unwrap().unwrap();
        let call = body.insns.iter().find(|f| f.instruction.opcode == OpCode::Call).unwrap();
        let at = start + call.instruction.offset as usize;
        // Keep the exception regions and stack effect of Marker(n) intact.
        patch.image[at..at + 5].copy_from_slice(&[0xfe, 0x0f, 0x26, 0x17, 0]); // localloc, pop, ldc.i4.1, nop
    }
    let dll = patch.save("localloc-verify");
    dotnet::assert_reference(&dll);
    exercise(&dll);
}

#[test]
fn dynamic_stack_storage_lives_until_the_allocating_method_returns() {
    let Some(dll) = dotnet::build("cil-stack-unwind", r#"
using System;
using System.Runtime.CompilerServices;
unsafe class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Fill(int count, bool fail) {
        int* scratch = stackalloc int[count];
        for (int i = 0; i < count; ++i) scratch[i] = i + 101;
        if (fail) throw new InvalidOperationException();
        return scratch[count - 1];
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Check(int count) {
        int* a = stackalloc int[4];
        int* b = stackalloc int[count];
        a[0] = 11;
        a[3] = 15;
        b[0] = 17;
        b[count - 1] = 25;
        int observed = 0;
        try {
            try { Fill(96, true); }
            finally { observed = Fill(96, false); }
        } catch (InvalidOperationException) {
            if (Fill(256, false) != 356 || observed != 196) return false;
            return a[0] == 11 && a[3] == 15 && b[0] == 17 && b[count - 1] == 25;
        }
        return false;
    }
    static int Main() => Check(8) && Check(65536) ? 0 : 1;
}
"#) else { return };
    exercise(&dll);
}

fn inspect(dll: &Path, method: &str, check: impl FnOnce(&lumen_vm::bytecode::Proto<lumen_cil::Runtime>)) {
    let mut universe = Universe::new();
    universe.configure_for(dll);
    let asm = universe.load_file(dll).unwrap();
    let def = universe.find_in(asm, "", "Program").unwrap();
    let mut rt = lumen_cil::Runtime::new(universe);
    let ty = rt.ts.type_from_def(def).unwrap();
    let m = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == method).unwrap();
    let proto = lumen_cil::translate::translate(&mut rt, m).unwrap();
    check(&proto);
}

#[test]
fn checked_casts_and_typed_function_pointer_fields() {
    let Some(dll) = dotnet::build("cil-pointer-boundaries", r#"
using System;
unsafe class Program {
    public delegate* managed<int, int> Next;
    static sbyte Small;
    static short Word;
    static object Anchor;
    static void Write(ref sbyte x, ref short y, ref object o, object replacement) {
        x = 1;
        y = 42;
        o = replacement;
    }
    static int Increment(int x) => x + 1;
    static T Apply<T>(delegate* managed<T, T> operation, T value) => operation(value);
    static int Low(int a, int b) => unchecked((byte)((byte)a * (byte)b + 1));
    static int Wide(int a) => unchecked((ushort)((byte)a + 7));
    static int Checked(int a, int b) => checked((byte)(unchecked((byte)a) + unchecked((byte)b)));
    static int Divide(int a, int b) => unchecked((byte)((byte)a / (byte)b));
    static bool OverflowSigned(double d) {
        try { _ = checked((long)d); return false; }
        catch (OverflowException) { return true; }
    }
    static bool OverflowUnsigned(double d) {
        try { _ = checked((ulong)d); return false; }
        catch (OverflowException) { return true; }
    }
    static int Main() {
        if (!OverflowSigned(9223372036854775808d) || OverflowSigned(9223372036854774784d) ||
            OverflowSigned(-9223372036854775808d) || !OverflowSigned(-9223372036854777856d)) return 1;
        if (!OverflowUnsigned(18446744073709551616d) || OverflowUnsigned(18446744073709549568d) ||
            OverflowUnsigned(-0.9) || !OverflowUnsigned(-1)) return 2;
        if (!OverflowSigned(double.NaN) || !OverflowUnsigned(double.PositiveInfinity)) return 3;
        if (Low(257, -2) != 255 || Wide(257) != 8 || Checked(256, 1) != 1) return 6;
        try { Divide(2, 256); return 7; } catch (DivideByZeroException) {}
        var target = new Program { Next = &Increment };
        Small = -1;
        Word = -1;
        Write(ref Small, ref Word, ref Anchor, target);
        GC.Collect();
        if (Small != 1 || Word != 42 || Anchor != target) return 5;
        Anchor = null;
        return target.Next(41) == 42 && Apply<int>(target.Next, 9) == 10 ? 0 : 4;
    }
}
"#) else { return };
    inspect(&dll, "Low", |p| {
        assert_eq!(p.insns().filter(|(_, i)| i.opcode() == lumen_cil::extops::CONV).count(), 1);
    });
    exercise(&dll);
}

#[test]
fn implicit_narrowing_byrefs_and_boxed_indirect_receivers() {
    // Roslyn always inserts explicit narrow conversions and has no syntax
    // for several of these IL forms. Use its metadata, replace the small
    // method bodies in a separate file and leave the cached build untouched.
    let Some(dll) = dotnet::build("cil-pointer-il", r#"
using System;
interface ICounter { int Increment(); }
struct Counter : ICounter { int n; public int Increment() => ++n; }
class CounterObject : ICounter { int n; public int Increment() => ++n; }
unsafe class Program {
    static short Narrow(int x) => (short)(x + 10);
    static ushort Unsigned(int x) => (ushort)(x + 11);
    static int FromNative(nint x) => (int)x + 12;
    static int Argument(short a, int b) => a + b + 13;
    static int ReadArgument(short a) => a;
    static int PassArgument(int x) => ReadArgument((short)x) + 10;
    static byte field;
    static int Static(int x) { field = (byte)x; return field; }
    static void Touch(ref short value) {}
    static int Local(int x) { short v = (short)x; Touch(ref v); return v; }
    static int Read(ref int p, long n) => p + (int)n + 14;
    static ulong Raw(object o) => (ulong)o.GetHashCode();
    static void TouchPointer(ref byte* p) {}
    static void Collect() { GC.Collect(); GC.WaitForPendingFinalizers(); }
    static ulong ViaPointer(object o) {
        byte* p = null;
        TouchPointer(ref p);
        GC.KeepAlive(o);
        return (ulong)p;
    }
    static int CallInstance(object o) {
        var f = (delegate* managed<byte[], int>)(void*)(nint)o.GetHashCode();
        return f(null) + 1000;
    }
    static int Main() {
        if (Narrow(0x1ffff) != -1 || Unsigned(-2) != 65534 || FromNative(-1) != -1) return 1;
        if (Argument(0, 0x18000) != -32768 || Local(0xf0064) != 100) return 2;
        if (PassArgument(0x1fffe) != -2 || Static(-2) != 254) return 6;
        int[] values = { 7, 42 };
        if (Read(ref values[0], 4) != 42 || Read(ref values[1], -4) != 7) return 3;
        object item = new object();
        if (Raw(item) == 0 || Raw(item) != ViaPointer(item) || Raw(null) != 0 || ViaPointer(null) != 0) return 4;
        object box = new Counter();
        if (CallInstance(box) != 1 || CallInstance(box) != 2 || CallInstance(new CounterObject()) != 1) return 5;
        return 0;
    }
}
"#) else { return };

    let mut patch = il::Fixture::new(&dll);
    for name in ["Narrow", "Unsigned", "FromNative"] {
        patch.replace("Program", name, &[0x02, 0x2a]); // ldarg.0, ret
    }
    patch.replace("Program", "Argument", &[0x03, 0x10, 0, 0x02, 0x2a]); // ldarg.1, starg.s 0, ldarg.0, ret
    patch.replace("Program", "Local", &[0x02, 0x0a, 0x06, 0x2a]); // ldarg.0, stloc.0, ldloc.0, ret
    let mut pass = vec![0x02, 0x28]; // pass the full int32 to a declared int16 argument
    pass.extend(patch.token("Program", "ReadArgument"));
    pass.push(0x2a);
    patch.replace("Program", "PassArgument", &pass);
    let static_code = patch.asm.method_body(patch.method("Program", "Static")).unwrap().unwrap().code;
    assert_eq!(&static_code[..3], &[0x02, 0xd2, 0x80]); // ldarg.0, conv.u1, stsfld
    let mut store = static_code.to_vec();
    store[1] = 0; // omit explicit narrowing on the static store
    patch.replace("Program", "Static", &store);
    patch.replace("Program", "Read", &[0x02, 0x03, 0x58, 0x4a, 0x2a]); // add, ldind.i4
    patch.replace("Program", "Raw", &[0x02, 0x6e, 0x2a]); // conv.u8
    let mut ptr = vec![0x02, 0x0a, 0x14, 0x10, 0, 0x28]; // keep only the byref, clear argument
    ptr.extend(patch.token("Program", "Collect"));
    ptr.extend([0x06, 0x6e, 0x2a]);
    patch.replace("Program", "ViaPointer", &ptr);

    let il = IlBody::decode(&patch.asm, patch.method("Program", "CallInstance")).unwrap().unwrap();
    let call = il.insns.iter().find(|f| f.instruction.opcode == OpCode::Calli).unwrap();
    let Operand::Sig(sig) = call.instruction.operand else { panic!("calli signature") };
    let mut instance = vec![0x02, 0x25, 0xfe, 0x07]; // ldarg.0, dup, ldvirtftn
    instance.extend(patch.token("ICounter", "Increment"));
    instance.push(0x29);
    instance.extend(sig.value().to_le_bytes());
    instance.push(0x2a);
    patch.replace("Program", "CallInstance", &instance);
    // Convert the standalone signature int(byte[]) to instance int().
    // The two unused bytes are empty blobs, preserving all other indices.
    let md = patch.asm.metadata();
    let row = md.tables().stand_alone_sig(sig.rid()).unwrap();
    let bytes = md.blobs().get(row.signature).unwrap();
    assert_eq!(bytes, &[0, 1, 8, 0x1d, 5]);
    let start = patch.offset(bytes) - 1;
    patch.image[start..start + 6].copy_from_slice(&[3, 0x20, 0, 8, 0, 0]);
    exercise(&patch.save("pointers"));
}

#[test]
fn pin_owners_survive_loops_filters_and_caller_transfer() {
    let refs = (0..24).map(|i| format!("ref int r{i} = ref Make({i});\n")).collect::<String>();
    let sum = (0..24).map(|i| format!(" + r{i}")).collect::<String>();
    let source = format!(r#"
using System;
using System.Runtime.CompilerServices;
class Program {{
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Make(int n) {{
        int[] values = new int[] {{ n }};
        return ref values[0];
    }}
    static ref int Wide() {{
        {refs}
        GC.Collect();
        if (0{sum} != 276) throw new Exception();
        return ref r16;
    }}
    static ref int First() {{
        ref int keep = ref Make(-1);
        for (int i = 0; i < 32; ++i) {{
            ref int item = ref Make(100 + i);
            if (i == 0) keep = ref item;
        }}
        GC.Collect();
        return ref keep;
    }}
    static int Filtered() {{
        ref int item = ref Make(33);
        try {{ throw new Exception(); }}
        catch (Exception e) when (e != null && Make(43) == 43) {{
            GC.Collect();
            return item;
        }}
    }}
    static int Main() {{
        ref int wide = ref Wide();
        ref int first = ref First();
        GC.Collect();
        if (wide != 16 || first != 100) return 1;
        return Filtered() == 33 ? 0 : 2;
    }}
}}
"#);
    let Some(dll) = dotnet::build("cil-pointer-owners", &source) else { return };
    for name in ["Wide", "First"] {
        inspect(&dll, name, |p| assert!(p.insns().any(|(_, i)| i.opcode() == lumen_cil::extops::PIN)));
    }
    exercise(&dll);
}

#[test]
fn distant_branches_preserve_loop_polls_and_catch_entries() {
    // The XOR extension uses two words. With the multiply and constants
    // this body exceeds the signed 16-bit reach in both directions.
    let step = "x = (x * 3) ^ 7;\n";
    let source = format!(r#"
using System;
class Program {{
    static int Large(int x, int n) {{
        try {{
            if (n < 0) throw new Exception();
            if (n > 0) do {{
                {}
            }} while (--n != 0);
            return x;
        }} catch (Exception) {{ return -1; }}
    }}
    static int Main() {{
        int x = 1;
        for (int i = 0; i < 14000; i++) {{ {step} }}
        return Large(1, -1) == -1 && Large(1, 0) == 1 && Large(1, 2) == x ? 0 : 1;
    }}
}}
"#, step.repeat(7000));
    let Some(dll) = dotnet::build("cil-far-branches", &source) else { return };
    inspect(&dll, "Large", |p| {
        assert!(p.insns().any(|(pc, i)| i.op() == Some(Op::JumpX) && i.target(pc).unwrap() > pc + i16::MAX as usize));
        assert!(p.insns().any(|(pc, i)| i.op() == Some(Op::JumpX) && i.target(pc).unwrap() + 32768 < pc));
        assert!(p.insns().any(|(_, i)| i.op() == Some(Op::JumpBack)));
    });
    exercise(&dll);
}
