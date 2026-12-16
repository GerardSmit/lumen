//! Check actual promotions as well as C# value semantics.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::{extops, metadata::Universe, translate::translate, Runtime};
use lumen_vm::bytecode::Op;
use std::time::Duration;

#[test]
fn scalar_fields_survive_calls_copies_and_branches() {
    let Some(dll) = dotnet::build(
        "cil-promotion",
        r#"
using System;
using System.Numerics;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
struct V {
    public float X, Y, Z;
    public V(float x, float y, float z) { X = x; Y = y; Z = z; }
    public static V operator +(V a, V b) => new V(a.X + b.X, a.Y + b.Y, a.Z + b.Z);
    public static V operator *(V a, float b) => new V(a.X * b, a.Y * b, a.Z * b);
    public V Cross(V b) => new V(Y*b.Z-Z*b.Y, Z*b.X-X*b.Z, X*b.Y-Y*b.X);
    public float Dot(V b) => X*b.X + Y*b.Y + Z*b.Z;
}
struct Point {
    public int X, Y;
    public Point(int x, int y) { X = x; Y = y; }
}
struct Wide { public long A, B; public double C, D; }
struct Managed { public string Text; public int N; }
[StructLayout(LayoutKind.Explicit)]
struct Union {
    [FieldOffset(0)] public int Bits;
    [FieldOffset(0)] public float Number;
}
class P {
    static Vector3 Advance(Vector3 p, Vector3 v, float dt) => p + v * dt;
    static V AdvanceCustom(V p, V v, float dt) => p + v * dt;
    static float Energy(Vector3 p) => Vector3.Dot(p, p);
    static float Helpers(float step) {
        var start = new Vector3(1, 2, 3);
        var finish = Advance(start, new Vector3(2, 4, 6), step);
        return Energy(finish) + start.Y;
    }
    static float CustomHelpers(float step) {
        var start = new V(1, 2, 3);
        var finish = AdvanceCustom(start, new V(2, 4, 6), step);
        return finish.Dot(finish) + start.Y;
    }
    static float Direction(float x, float y) {
        var a = new Vector3(x, y, 0);
        var unit = Vector3.Normalize(a);
        var hit = Vector3.Reflect(unit, Vector3.UnitY);
        return hit.Y;
    }
    static float Distances(float x, float y) {
        var v = new Vector3(x, y, 0);
        return v.Length() + Vector3.Distance(v, Vector3.Zero);
    }
    static float Blend(float step) {
        var a = new Vector3(1, 2, 3);
        var b = new Vector3(5, 6, 7);
        var x = Vector3.Lerp(a, b, step);
        var y = Vector3.Lerp(a, b, new Vector3(0, .5f, 1));
        return x.X + y.Y + y.Z;
    }
    static float Roots(float x) {
        var a = Vector2.SquareRoot(Vector2.Abs(new Vector2(x, -4)));
        var b = -new Vector4(x, 0, 0, 1);
        return a.X + a.Y + b.X;
    }
    static float Framework(float x, float scale) {
        var a = new Vector3(x, 2, 3);
        var b = new Vector3(2, -1, 3);
        var c = Vector3.Cross(a, b);
        var p = a + scale * Vector3.UnitY;
        return c.LengthSquared() + Vector3.DistanceSquared(a, p);
    }
    static float OtherWidths(float x) {
        var a = new Vector2(x, 2) * new Vector2(3);
        var b = new Vector4(x, 2, 3, 4) + Vector4.One;
        return Vector2.Dot(a, a) + Vector4.Dot(b, b);
    }
    static float Pairwise(float x) {
        // Distinguishes the two half sums from a left-to-right reduction.
        return Vector4.Dot(new Vector4(x, 1, -x, 1), Vector4.One);
    }
    static float Integrate(float step, int count) {
        var p = new Vector3(1, 2, 3);
        for (int i = 0; i < count; i++) p += step * Vector3.UnitY;
        return p.Y;
    }
    static float Update(float x, int count) {
        var p = new V(x, 2, 3);
        var axis = new V(0, 1, 0);
        var step = new V(1, 2, 3);
        for (int i = 0; i < count; i++) {
            p = p + step;
            if (i == 1) p = p.Cross(axis);
        }
        return p.Dot(p);
    }
    static bool Mixed(long n, double d) {
        Wide a = default;
        a.A = n;
        a.C = d;
        Wide b = a;
        b.A += n;
        b.C *= d;
        return a.A == n && b.A == 2*n && a.C == d && b.C == d*d && b.B == 0 && b.D == 0;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Bump(ref Point p) { p.X += p.Y; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int ByValue(Point p) { p.X += 7; return p.X; }
    static int Copy(int x) {
        var a = new Point(x, 2);
        var b = a;
        Bump(ref b);
        a.X += 1;
        return a.X + b.X;
    }
    static int Choose(bool useA) {
        var a = new Point(1, 2);
        var b = new Point(3, 4);
        ref Point p = ref (useA ? ref a : ref b);
        Bump(ref p);
        return 10 * a.X + b.X;
    }
    static int Overlap(float x) {
        Union u = default;
        u.Number = x;
        return u.Bits;
    }
    static int Count(string s) {
        Managed a = default;
        a.Text = s;
        var b = a;
        a.Text = "a";
        return a.Text.Length + b.Text.Length;
    }
    static int Main() {
        if (Integrate(.5f, 4) != 4 || Integrate(-.25f, 8) != 0) return 8;
        if (Helpers(.5f) != 58 || CustomHelpers(-.5f) != 2 || CustomHelpers(.5f) != 58) return 9;
        if (Direction(3, 4) != -.8f || !float.IsNaN(Direction(0, 0))) return 10;
        if (Distances(3, 4) != 10 || Blend(.5f) != 14 || Blend(-1) != 8 || Roots(-9) != 14) return 11;
        if (Update(1, 0) != 14 || Update(1, 9) != 776) return 1;
        if (!Mixed(0x100000002, 2.5)) return 2;
        if (Copy(5) != 13 || Choose(true) != 33 || Choose(false) != 17) return 3;
        var a = new Point(1, 2);
        if (ByValue(a) != 8 || a.X != 1) return 4;
        if (Overlap(1.0f) != 0x3f800000 || Count("game") != 5) return 5;
        if (Framework(1, 3) != 124 || OtherWidths(1) != 99 || Pairwise(1e20f) != 0) return 6;
        if (float.MultiplyAddEstimate(3, 5, 2) != 17 || double.MultiplyAddEstimate(3, 5, 2) != 17) return 7;
        return 0;
    }
}
"#,
    ) else {
        return;
    };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut rt = Runtime::new(universe);
    let def = rt.ts.universe.find_in(asm, "", "P").unwrap();
    let ty = rt.ts.type_from_def(def).unwrap();
    for name in [
        "Direction",
        "Distances",
        "Blend",
        "Roots",
        "Helpers",
        "CustomHelpers",
        "Update",
        "Mixed",
        "Copy",
        "Choose",
        "Overlap",
        "Count",
        "Framework",
        "OtherWidths",
        "Pairwise",
        "Integrate",
    ] {
        let method = rt
            .ts
            .ty(ty)
            .methods
            .iter()
            .copied()
            .find(|&m| rt.ts.method(m).name == name)
            .unwrap();
        let p = translate(&mut rt, method).unwrap();
        let has = |op| p.insns().any(|(_, i)| i.opcode() == op);
        match name {
            "Update" | "Mixed" | "Framework" | "OtherWidths" | "Pairwise" | "Integrate" | "Helpers" | "CustomHelpers"
            | "Direction" | "Distances" | "Blend" | "Roots" => {
                for op in [
                    extops::FRAME,
                    extops::LEA,
                    extops::COPY,
                    extops::ZERO,
                    extops::LDFLD,
                    extops::STFLD,
                    Op::Call as u8,
                ] {
                    assert!(!has(op), "{name} still uses {op}: {}", p.disassemble());
                }
                if name == "Update" {
                    assert!(
                        has(Op::MulF32 as u8) && has(Op::SubF32 as u8),
                        "{}",
                        p.disassemble()
                    );
                }
            }
            "Copy" => {
                assert!(
                    has(extops::FRAME) && has(Op::Call as u8),
                    "{}",
                    p.disassemble()
                );
                assert!(
                    !has(extops::COPY),
                    "the caller's private copy escaped: {}",
                    p.disassemble()
                );
            }
            _ => assert!(
                has(extops::FRAME),
                "{name} needs addressable storage: {}",
                p.disassemble()
            ),
        }
    }
    for mode in ["off", "traces", "eager"] {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn boxed_numeric_boundaries_use_the_declared_type() {
    let Some(dll) = dotnet::build(
        "cil-numeric-boundaries",
        r#"
using System;
using System.Numerics;
using System.Reflection;
struct Length {
    public float Squared { get; }
    public Length(Vector3 v) { Squared = v.LengthSquared(); }
}
class P {
    public static int Select(float value) => (int)value + 1;
    public static int Select(double value) => (int)value + 2;
    static int Cast(double x) => (int)(dynamic)x;
    static int Narrow(int x) => checked((byte)(dynamic)x);
    static ulong Extend(int x) => (ulong)(dynamic)x;
    static int Main() {
        var a = typeof(P).GetMethod("Select", new[] {typeof(float)});
        var b = typeof(P).GetMethod("Select", new[] {typeof(double)});
        if ((int)a.Invoke(null, new object[] {3f}) != 4 ||
            (int)b.Invoke(null, new object[] {3d}) != 5) return 1;
        var ctor = typeof(Length).GetConstructors()[0];
        if (ctor.GetParameters()[0].ParameterType != typeof(Vector3)) return 2;
        var v = ctor.Invoke(new object[] {new Vector3(1, 2, 3)});
        if (((Length)v).Squared != 14) return 3;
        try { ctor.Invoke(new object[] {1}); return 4; } catch (ArgumentException) {}
        var p = typeof(Length).GetProperty("Squared");
        if (p.PropertyType != typeof(float) || (float)p.GetValue(v) != 14) return 5;
        double d = -7.5;
        Func<int> captured = () => (int)(dynamic)d;
        if (Cast(8.9) != 8 || captured() != -7 || Extend(-1) != ulong.MaxValue) return 6;
        try { Narrow(256); return 7; } catch (OverflowException) {}
        if (Narrow(255) != 255) return 8;
        var now = DateTime.UtcNow;
        if (now.Kind != DateTimeKind.Utc || now.Ticks < DateTime.UnixEpoch.Ticks) return 9;
        return 0;
    }
}
"#,
    ) else {
        return;
    };
    for mode in ["off", "traces", "eager"] {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn wide_numeric_calls_keep_evaluation_order_and_typed_homes() {
    let params = (0..260).map(|i| format!("int p{i}")).collect::<Vec<_>>().join(", ");
    let args = (0..260).map(|i| format!("x + {i}")).collect::<Vec<_>>().join(", ");
    let source = format!(r#"
class P {{
    static int Many({params}) {{
        p259 += p0;
        return p259 - p255 + p128;
    }}
    static int F(int x) => 3 * x + Many({args}) + Many({args});
    static int Main() => F(5) == 299 && F(-6) == 222 ? 0 : 1;
}}
"#);
    let Some(dll) = dotnet::build("cil-wide-numeric", &source) else {
        return;
    };
    for mode in ["off", "traces", "eager"] {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn pointers_and_runtime_type_identity() {
    let Some(dll) = dotnet::build(
        "cil-reference-semantics",
        r#"
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
struct S { public int N; }
class E<T> : Exception {}
[StructLayout(LayoutKind.Explicit)]
struct Bad {
    [FieldOffset(0)] public object A;
    [FieldOffset(0)] public int B;
}
class P {
    static bool Catch<T>() {
        try { throw new E<T>(); }
        catch (E<T>) { return true; }
        catch (Exception) { return false; }
    }
    static Type Of<T>(T value) => value.GetType();
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Invalid() { Bad b = default; b.B = 2; return b.B; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static unsafe void Write(int n) { byte* p = stackalloc byte[n]; *p = 1; }
    static unsafe int Main() {
        var s = new S { N = 14 };
        if (Of(s) != typeof(S) || Of("abc") != typeof(string)) return 1;
        try { Of<string>(null); return 2; } catch (NullReferenceException) {}
        if (!Catch<string>() || !Catch<object>() || !Catch<S>()) return 3;
        TypedReference r = __makeref(s);
        if (__reftype(r) != typeof(S)) return 4;
        __refvalue(r, S).N++;
        if (s.N != 15) return 5;
        try { __refvalue(r, int) = 2; return 6; } catch (InvalidCastException) {}
        try { Invalid(); return 7; } catch (TypeLoadException) {}
        Unsafe.CopyBlock(null, null, 0);
        Unsafe.InitBlock(null, 10, 0);
        try { Write(0); return 8; } catch (NullReferenceException) {}
        return 0;
    }
}
"#,
    ) else {
        return;
    };
    for mode in ["off", "traces", "eager"] {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}
