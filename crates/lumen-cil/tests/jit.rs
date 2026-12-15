//! The shared JIT on C#: each program runs interpreted (`LUMEN_VM_JIT=0`), compiled at the first
//! entry of every method (`eager`) and with the default tiering, and the three runs must print
//! the same and exit with 0. Programs are built with the installed .NET SDK (cached under
//! `<target dir>/cil-jit/`); without an SDK and a cached build the tests do nothing.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(120);

fn check(src: &str) {
    let Some(dll) = dotnet::build("cil-jit", src) else { return };
    let interp = dotnet::run(&dll, Some("0"), TIMEOUT);
    assert_eq!(interp.code, 0, "interpreted run failed:\n{}{}", interp.stdout, interp.stderr);
    assert!(!interp.stdout.is_empty(), "the program printed nothing");
    for mode in [Some("eager"), None] {
        let r = dotnet::run(&dll, mode, TIMEOUT);
        let name = mode.unwrap_or("default");
        assert_eq!(r.code, 0, "{name} run failed:\n{}{}", r.stdout, r.stderr);
        assert_eq!(r.stdout, interp.stdout, "{name} run differs from the interpreter\nstderr: {}", r.stderr);
    }
}

#[test]
fn guarded_fields_byrefs_and_overlapping_struct_copies() {
    check(
        r#"
using System;
using System.Runtime.InteropServices;
struct Triple { public int A, B, C; }
[StructLayout(LayoutKind.Explicit)]
struct Window {
    [FieldOffset(0)] public Triple Left;
    [FieldOffset(4)] public Triple Right;
}
class Box { public Window Data; public float F; public long L; }
class P {
    static int Read(Box b) => b.Data.Right.C;
    static void Set(ref int p, int x) => p = x;
    static void Shift(ref Window w) { w.Right = w.Left; }
    static int Main() {
        var b = new Box();
        b.F = -0.0f;
        b.L = 1L << 46;
        b.Data.Left = new Triple { A = 10, B = 20, C = 30 };
        Set(ref b.Data.Left.B, 22);
        Shift(ref b.Data);
        if (b.Data.Right.A != 10 || b.Data.Right.B != 22 || Read(b) != 30) return 1;
        if (b.L != 1L << 46 || BitConverter.SingleToInt32Bits(b.F) != int.MinValue) return 2;
        b.Data.Right = default;
        if (Read(b) != 0 || b.Data.Left.A != 10) return 3;
        try { Read(null); return 4; } catch (NullReferenceException) {}
        Console.WriteLine(b.Data.Left.A);
        return 0;
    }
}
"#,
    );
}

#[test]
fn getter_struct_copy_and_numeric_intrinsics() {
    check(
        r#"
using System;
using System.Threading;
class Item {
    public int Count { get; set; }
    public virtual int Score => Count;
}
class Derived : Item { public override int Score => 42; }
struct Pair {
    public Item Item;
    public int Value { get; set; }
}
class P {
    static Pair Copy(Pair p) => p;
    static int Main() {
        var a = new Pair { Item = new Derived { Count = 5 }, Value = 9 };
        var b = Copy(a);
        a = default;
        if (b.Value != 9 || b.Item.Count != 5 || b.Item.Score != 42) return 1;
        try { _ = a.Item.Count; return 2; } catch (NullReferenceException) {}
        int n = 3;
        if (Interlocked.Add(ref n, 4) != 7 || n != 7) return 3;
        float x = BitConverter.UInt32BitsToSingle(0xffc01234u);
        if (BitConverter.SingleToUInt32Bits(MathF.Min(x, 1)) != 0xffc01234u) return 4;
        if (Math.Max(uint.MaxValue, 1u) != uint.MaxValue) return 5;
        try { _ = Math.Abs(int.MinValue); return 6; } catch (OverflowException) {}
        Console.WriteLine(b.Item.Count);
        return 0;
    }
}
"#,
    );
}

#[test]
fn int32_operations() {
    check(
        r#"
using System;
class P {
    static int Ops(int a, int b) {
        int r = a + b;
        r ^= a - b;
        r += a * b;
        if (b != 0 && !(a == int.MinValue && b == -1)) { r += a / b; r += a % b; }
        if (b != 0) { r += (int)((uint)a / (uint)b); r += (int)((uint)a % (uint)b); }
        r += (a & b) | (a ^ b);
        r += a << b;
        r += a >> b;
        r += (int)((uint)a >> b);
        r += (a < b ? 1 : 0) + (a <= b ? 2 : 0) + (a > b ? 4 : 0) + (a >= b ? 8 : 0) + (a == b ? 16 : 0) + (a != b ? 32 : 0);
        r += ((uint)a < (uint)b ? 64 : 0) + ((uint)a > (uint)b ? 128 : 0) + ((uint)a <= (uint)b ? 256 : 0) + ((uint)a >= (uint)b ? 512 : 0);
        bool lt = a < b;
        if (lt) r++;
        return r;
    }

    static int Fib(int n) => n < 2 ? n : Fib(n - 1) + Fib(n - 2);

    static void Main() {
        int[] vals = { 0, 1, -1, 2, -2, 7, -7, 31, 32, 33, int.MaxValue, int.MinValue, 123456789, -987654321 };
        long acc = 0;
        foreach (int a in vals)
            foreach (int b in vals)
                acc = acc * 31 + Ops(a, b);
        Console.WriteLine(acc);
        Console.WriteLine(Fib(24));
        int s = 0;
        for (int i = 0; i < 200000; i++) {
            s += i * 3 ^ (i >> 2);
            s %= 1000003;
        }
        Console.WriteLine(s);
        int zero = vals[0], one = vals[1];
        try { Console.WriteLine(5 / zero); } catch (DivideByZeroException) { Console.WriteLine("divide by zero"); }
        try { Console.WriteLine(5 % zero); } catch (DivideByZeroException) { Console.WriteLine("remainder by zero"); }
        try { Console.WriteLine(int.MinValue / (zero - one)); } catch (OverflowException) { Console.WriteLine("overflow"); }
        try { checked { int x = int.MaxValue; x += one; Console.WriteLine(x); } } catch (OverflowException) { Console.WriteLine("checked add"); }
        try { checked { int x = int.MinValue; x *= one + one; Console.WriteLine(x); } } catch (OverflowException) { Console.WriteLine("checked mul"); }
        uint u = 0;
        for (uint i = 1; i < 5000; i++) u = u * 2654435761u + i;
        Console.WriteLine(u);
        int w = 0;
        while (w < 1000) { w += 7; if (w % 13 == 0) continue; w++; }
        Console.WriteLine(w);
        do { w -= 3; } while (w > 0);
        Console.WriteLine(w);
    }
}
"#,
    );
}

#[test]
fn int64_and_float64() {
    check(
        r#"
using System;
class P {
    static double Poly(double x) { double r = 0; for (int i = 0; i < 10; i++) r = r * x + i; return r; }

    static long Collatz(long n) {
        long steps = 0;
        while (n != 1) { n = (n & 1) == 0 ? n / 2 : 3 * n + 1; steps++; }
        return steps;
    }

    static long Hash(long h, long v) => (h ^ v) * 1099511628211L;

    static void Main() {
        double sum = 0;
        for (int i = -50; i < 50; i++) sum += Poly(i * 0.03125);
        Console.WriteLine(sum);
        long best = 0, arg = 0;
        for (long n = 1; n < 3000; n++) { long c = Collatz(n); if (c > best) { best = c; arg = n; } }
        Console.WriteLine($"{arg} {best}");
        long h = unchecked((long)14695981039346656037UL);
        for (long v = 0; v < 10000; v++) h = Hash(h, v);
        Console.WriteLine(h);
        double nan = double.NaN, one = 1.0;
        Console.WriteLine($"{nan < one} {nan >= one} {!(nan < one)} {nan == nan} {nan != nan} {one / 0.0} {-one / 0.0}");
        int k = 0;
        for (double d = 0; d < 10; d += 0.25) if (!(d >= 5)) k++;
        Console.WriteLine(k);
        long big = long.MaxValue;
        Console.WriteLine(unchecked(big + 1));
        Console.WriteLine(unchecked(big * 3));
        try { checked { long x = big; x++; Console.WriteLine(x); } } catch (OverflowException) { Console.WriteLine("checked long"); }
        long zero = k - k;
        try { Console.WriteLine(big / zero); } catch (DivideByZeroException) { Console.WriteLine("long divide by zero"); }
        int ii = 1234567;
        double asd = ii;
        long asl = ii;
        float f = ii;
        int back = (int)(asd * 1.5);
        Console.WriteLine($"{asd} {asl} {f} {back} {(long)(asd * asd)} {(int)-2.75} {(uint)3.99}");
        float fs = 0;
        for (int i = 0; i < 1000; i++) fs += i * 0.5f;
        Console.WriteLine(fs);
    }
}
"#,
    );
}

#[test]
fn objects_structs_and_collections() {
    check(
        r#"
using System;
using System.Collections.Generic;
using System.Text;

struct V3 {
    public float X, Y, Z;
    public V3(float x, float y, float z) { X = x; Y = y; Z = z; }
    public static V3 operator +(V3 a, V3 b) => new V3(a.X + b.X, a.Y + b.Y, a.Z + b.Z);
    public static V3 operator *(V3 a, float s) => new V3(a.X * s, a.Y * s, a.Z * s);
    public float Dot(V3 o) => X * o.X + Y * o.Y + Z * o.Z;
}

abstract class Shape { public abstract double Area(); }
class Square : Shape { public double S; public Square(double s) { S = s; } public override double Area() => S * S; }
class Circle : Shape { public double R; public Circle(double r) { R = r; } public override double Area() => 3.0 * R * R; }
class Node { public int Val; public Node Next; }
interface ICounter { int Next(); }
class Counter : ICounter { int n; public int Next() => ++n; }

class P {
    static int counter;

    static T Max<T>(T a, T b) where T : IComparable<T> => a.CompareTo(b) >= 0 ? a : b;

    static void Main() {
        V3 acc = default;
        for (int i = 0; i < 1000; i++) acc = acc + new V3(i, i * 0.5f, -i) * 0.25f;
        Console.WriteLine($"{acc.X} {acc.Y} {acc.Z} {acc.Dot(new V3(1, 1, 1))}");

        Shape[] shapes = new Shape[100];
        for (int i = 0; i < shapes.Length; i++) shapes[i] = i % 2 == 0 ? new Square(i) : new Circle(i);
        double area = 0;
        foreach (Shape s in shapes) area += s.Area();
        Console.WriteLine(area);

        Node head = null;
        for (int i = 0; i < 500; i++) head = new Node { Val = i, Next = head };
        int total = 0;
        for (Node n = head; n != null; n = n.Next) total += n.Val;
        Console.WriteLine(total);

        int[] arr = new int[1000];
        for (int i = 0; i < arr.Length; i++) arr[i] = i * i % 97;
        long asum = 0;
        for (int i = 0; i < arr.Length; i++) asum += arr[i];
        Console.WriteLine(asum);
        try { arr[arr.Length] = 1; } catch (IndexOutOfRangeException) { Console.WriteLine("index"); }

        var list = new List<int>();
        for (int i = 0; i < 10000; i++) list.Add(i ^ 0x55);
        long lsum = 0;
        for (int i = 0; i < list.Count; i++) lsum += list[i];
        foreach (int x in list) lsum -= x / 2;
        Console.WriteLine(lsum);

        var dict = new Dictionary<int, int>();
        for (int i = 0; i < 5000; i++) { dict.TryGetValue(i % 100, out int v); dict[i % 100] = v + i; }
        Console.WriteLine($"{dict.Count} {dict[7]} {dict[99]}");

        var sb = new StringBuilder();
        for (int i = 0; i < 50; i++) sb.Append(i % 10);
        Console.WriteLine(sb.ToString());

        int caught = 0;
        for (int i = 0; i < 100; i++) {
            try { if (i % 10 == 0) throw new InvalidOperationException(i.ToString()); caught += i; }
            catch (Exception e) { caught -= e.Message.Length; }
        }
        Console.WriteLine(caught);

        Node none = null;
        try { none.Val = 1; } catch (NullReferenceException) { Console.WriteLine("null"); }
        object o = "text";
        try { var sq = (Square)o; Console.WriteLine(sq.S); } catch (InvalidCastException) { Console.WriteLine("cast"); }

        for (int i = 0; i < 1000; i++) counter++;
        Console.WriteLine(counter);

        ICounter c = new Counter();
        int cs = 0;
        for (int i = 0; i < 1000; i++) cs += c.Next();
        Console.WriteLine(cs);

        Func<int, int> twice = x => x * 2;
        int fsum = 0;
        for (int i = 0; i < 1000; i++) fsum += twice(i);
        Console.WriteLine(fsum);

        Console.WriteLine($"{Max(3, 9)} {Max(2.5, -1.0)} {Max("a", "b")}");
        object boxed = 41;
        Console.WriteLine((int)boxed + 1);
    }
}
"#,
    );
}

#[test]
fn typed_arithmetic_rounding_wrapping_and_exceptions() {
    check(
        r#"
using System;
class P {
    static float Round(float x, float y) => (x + y) - x;
    static double Double(double x, double y) => (x + y) - x;
    static float Fraction(float a, float b) => ((a + b) * b - a) / b % a;
    static long Wrap(long a, long b) => (a + b) * b;
    static long Divide(long a, long b) => (a + 1) / b;
    static int Divide32(int a, int b) => (a + 1) / b;
    static long Remainder(long a, long b) => a % b;
    static long RemainderK(long a) => a % -1;
    static int Remainder32(int a, int b) => a % b;
    static int Main() {
        for (int i = 0; i < 80; i++) {
            if (Round(16777216f, 1f) != 0f || Double(16777216d, 1d) != 1d) return 1;
            if (Fraction(3f, 2f) != 0.5f || !float.IsNaN(Fraction(3f, 0f))) return 2;
            if (Wrap(long.MaxValue, 1) != long.MinValue || Divide(-8, 2) != -3) return 3;
        }
        long sum = 0;
        for (int i = 0; i < 200000; i++) sum += Remainder(-i, 7) + RemainderK(i) + Remainder32(i, -7);
        Console.WriteLine(sum);
        try { Divide(long.MaxValue, -1); return 4; } catch (OverflowException) {}
        try { Divide32(int.MaxValue, -1); return 5; } catch (OverflowException) {}
        try { Divide(0, 0); return 6; } catch (DivideByZeroException) {}
        try { Remainder(long.MinValue, -1); return 7; } catch (OverflowException) {}
        try { RemainderK(long.MinValue); return 8; } catch (OverflowException) {}
        try { Remainder32(int.MinValue, -1); return 9; } catch (OverflowException) {}
        try { Remainder(1, 0); return 10; } catch (DivideByZeroException) {}
        Console.WriteLine("ok");
        return 0;
    }
}
"#,
    );
}
