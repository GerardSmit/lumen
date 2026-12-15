//! Hot methods give the same results and exceptions in native code as in the interpreter: each
//! case runs cold and hot in every JIT mode, over inputs that leave the paths it was compiled for.

use std::time::Duration;

#[path = "support/dotnet.rs"]
mod dotnet;

const SOURCE: &str = r#"
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Runtime.Intrinsics;
using System.Text;
using System.Threading;

struct Vec { public float X, Y; public Vec(float x, float y) { X = x; Y = y; } }
struct Tagged { public string Name; public int N; public object Data; }
struct Big { public long A, B, C, D, E, F, G, H, I; }
interface IShape { float Area(float k); }
sealed class Square : IShape { public float Side; public float Area(float k) => Side * Side * k; }
sealed class Circle : IShape { public float R; public float Area(float k) => R < 0 ? throw new ArgumentException("r") : R * R * 3f * k; }
[Flags] enum Bits { None = 0, A = 1, B = 2, C = 4, All = 7, High = int.MinValue }
[Flags] enum Narrow : byte { A = 1, Top = 128 }
[Flags] enum Long : long { A = 1, Far = 1L << 40 }
class Base { }
class Derived : Base { }
sealed class Node { public Node Next; public int V; public Tagged T; public Vec P; }

static unsafe class P {
    static readonly int Limit = int.Parse("7");
    static readonly string Text = "fixed";
    static int plain;
    static Vec vec;
    static Tagged tagged;
    [ThreadStatic] static int mine;

    static int Ints(int a, int b) {
        int r = a + b * 3 - (a ^ b);
        if (a > b) r -= a & 255; else r |= b;
        for (int i = 0; i < 3; i++) r = (r << 3) + (r >> 5) + (int)((uint)r >> 7) + i;
        return r % 1000003 + (b == 0 ? 0 : a / b);
    }
    static long Longs(long a, long b, uint c) {
        long r = a * b + c;
        if (a < b) r ^= (long)((ulong)a >> 3);
        r += (a >> (int)(c & 63)) - (b << (int)(c & 7));
        return r + (c > 5u ? (long)c : -1L) + ((ulong)a > (ulong)b ? 1 : 2);
    }
    static string Small(int v) => (sbyte)v + "," + (byte)v + "," + (short)v + "," + (ushort)v + "," + (uint)v + "," + (long)v + "," + (ulong)(uint)v;
    static string Reals(float f, double d) => (int)f + "," + (long)d + "," + (float)d + "," + (double)f + "," + (uint)(long)Math.Abs(d);
    static float Singles(float a, float b) {
        float r = a * b - a / (b + 0.5f);
        if (a < b) r += a; else if (a >= b) r -= b;
        if (a != a || !(a > b)) r = -r;
        return r % 13.25f;
    }
    static string Maths(float a, double d) {
        float s = MathF.Sqrt(a) + MathF.Abs(a) + MathF.Floor(a) + MathF.Ceiling(a) + MathF.Sin(a) + MathF.Cos(a);
        double t = Math.Sqrt(d) + Math.Abs(d) + Math.Floor(d) + Math.Ceiling(d) + Math.Sin(d) + Math.Exp(d / 64);
        return s.ToString("R") + " " + t.ToString("R") + " " + MathF.Min(a, 1.5f) + " " + MathF.Max(a, 1.5f) + " " + MathF.Min(a, float.NaN) + " " + Math.Max(0.0, -d);
    }
    static int Array(int[] a, int i) { a[i] += 3; return a[i] * 2 + a.Length; }
    static string Refs(object[] a, int i, object v) { a[i] = v; return (a[i] ?? "null").ToString() + a.Length; }
    static float Vecs(Vec[] a, int i) { ref Vec v = ref a[i]; v.X += v.Y; a[i].Y -= 1; Vec c = a[i]; return c.X * 2 + c.Y; }
    static int Nulls(Node n) => n == null ? -1 : n.Next != null ? n.Next.V + n.V : n.V;
    static int Deref(Node n) => n.Next.V;
    static Vec Scale(Vec v, float k) => new Vec(v.X * k, v.Y * k);
    static Vec Pick(Vec a, Vec b, int k) { Vec r = k > 2 ? Scale(a, k) : Scale(b, 0.5f); r.X += Scale(Scale(r, 2), 3).Y; return r; }
    static Tagged Tag(string s, int n) => new Tagged { Name = s, N = n, Data = n % 3 == 0 ? null : (object)s };
    static string Tags(string s, int n) { Tagged t = Tag(s, n); Tagged u = n % 2 == 0 ? t : Tag(t.Name + "!", t.N + 1); tagged = u; t.Name = "x"; return u.Name + u.N + (u.Data ?? "-") + t.Name; }
    static void Fill(ref Big b, long v) { b.A = v; b.I = v * 2; b.E = b.A + b.I; }
    static long Bigs(long v) { Big b = default; Fill(ref b, v); Big c = b; c.A = 1; return b.A + c.A + c.E + c.I + b.H; }
    static int Span(Span<int> s, int i) { s[i] = i * 2; int t = 0; foreach (int x in s) t += x; return t; }
    static long Bytes(byte[] data, int n) {
        fixed (byte* p = data) {
            byte* q = p + n;
            long r = q - p;
            for (byte* x = p; x < q; x++) r = r * 31 + *x;
            *(int*)p = (int)r;
            return r + ((nint)q - (nint)p) + (p != null && q > p ? 1 : 0) + (int)((nuint)q & 0);
        }
    }
    static long Native(nint a, nuint b, int c) => (long)(a * c + (nint)b) + (a < (nint)b ? 1 : 0) + (long)(b >> 1);
    static int Cast(int v) => checked((sbyte)v) + checked(v * 70000);
    static int Statics(int v) { plain += v; mine += 1; vec.X = v; vec.Y = vec.X + Limit; return plain + mine + (int)vec.Y + Text.Length; }
    static float Shape(IShape s, float k) => s.Area(k) + 1;
    static bool Same(object a, object b) => a == b || !(a != null);
    static int Wide(int[] a) {
        int s = 0, i = 0;
        if (Vector128.IsHardwareAccelerated && a.Length >= 4) {
            Vector128<int> v = default;
            for (; i + 4 <= a.Length; i += 4) v += Vector128.Create(a[i], a[i + 1], a[i + 2], a[i + 3]);
            s = Vector128.Sum(v);
        }
        for (; i < a.Length; i++) s += a[i];
        return s;
    }
    static int Compare(double a, double b) => (a < b ? 1 : 0) + (a <= b ? 2 : 0) + (a > b ? 4 : 0) + (a >= b ? 8 : 0) + (a == b ? 16 : 0) + (a != b ? 32 : 0);
    static bool Has(Bits v, Bits f) => v.HasFlag(f);
    static int HasMany(Bits v, Narrow s, Long w, int k) {
        int r = v.HasFlag(Bits.A | Bits.C) ? 1 : 0;
        if (s.HasFlag(Narrow.Top)) r |= 2;
        if (!w.HasFlag(Long.Far)) r |= 4;
        if (v.HasFlag(k > 2 ? Bits.B : Bits.C)) r |= 8;
        return v.HasFlag(v = Bits.All) ? r | 16 : r;
    }
    static bool HasOther(Bits v, Enum f) => v.HasFlag(f);
    static int Boxes(int v, long w) {
        object a = v, b = a, c = v;
        v += 5;
        int r = (int)a + (ReferenceEquals(a, b) ? 1 : 0) + (ReferenceEquals(a, c) ? 2 : 0) + (ReferenceEquals((object)v, (object)v) ? 4 : 0);
        return r + Through<int, int>(v) + (int)Through<long, long>(w) + (int)Through<Bits, int>((Bits)v);
    }
    static U Through<T, U>(T v) => (U)(object)v;
    static int Types(object o) {
        int r = 0;
        if (o.GetType() == typeof(Base)) r |= 1;
        if (o.GetType() != typeof(Derived)) r |= 2;
        if (o.GetType() == typeof(string)) r |= 4;
        if (o.GetType() == typeof(Bits)) r |= 8;
        if (o.GetType() == typeof(int)) r |= 16;
        if (o.GetType() == typeof(int[])) r |= 32;
        Type t = o.GetType();
        return r | (t == typeof(Base) ? 64 : 0) | (t != typeof(Derived) ? 128 : 0);
    }
    static int Shapes<T>() => (typeof(T).IsPrimitive ? 1 : 0) | (typeof(T).IsEnum ? 2 : 0) | (typeof(T).IsValueType ? 4 : 0) | (typeof(T).IsByRefLike ? 8 : 0) | (typeof(T) == typeof(int) ? 16 : 0);
    static int Known() => (typeof(int).IsPrimitive ? 1 : 0) | (typeof(Bits).IsPrimitive ? 2 : 0) | (typeof(Bits).IsEnum ? 4 : 0) | (typeof(string).IsValueType ? 8 : 0)
        | (typeof(Vec).IsValueType ? 16 : 0) | (typeof(Span<int>).IsByRefLike ? 32 : 0) | (typeof(int) == typeof(uint) ? 64 : 0) | (typeof(nint).IsPrimitive ? 128 : 0) | (typeof(decimal).IsPrimitive ? 256 : 0);
    static int Walk(Node n) { int s = 0; while (n != null) { s = s * 3 + n.V; n.T.N++; n.P.X += 1; if (n.T.Name == null) n.T.Name = "n" + n.V; n = n.Next; } return s; }

    static string Try(Func<object> f) { try { return Convert.ToString(f(), System.Globalization.CultureInfo.InvariantCulture); } catch (Exception e) { return e.GetType().Name; } }

    static readonly object box = new object();
    static string All() {
        plain = 0; mine = 0;
        var s = new StringBuilder();
        int[] ints = { 0, 1, -1, 7, 64, 255, 256, 40000, -40000, int.MaxValue, int.MinValue };
        float[] reals = { 0f, -0f, 1.5f, -2.25f, 1e9f, 1e30f, float.NaN, float.PositiveInfinity };
        foreach (int a in ints) {
            s.Append(Small(a)).Append(' ').Append(Try(() => Cast(a))).Append(' ').Append(Statics(a)).Append(' ').Append(Bigs(a)).Append(' ');
            foreach (int b in ints) {
                s.Append(a == int.MinValue && b == -1 ? 0 : Ints(a, b)).Append(' ').Append(Longs((long)a << 20 | 5, b, (uint)a)).Append(' ');
                s.Append(Native(a, (nuint)(uint)b, b)).Append(' ').Append(Compare(a, b)).Append(' ');
            }
            s.Append('\n');
        }
        foreach (float a in reals) {
            if (Math.Abs(a) < 1e9f) s.Append(Reals(a, a * 3.0)).Append(' ');
            s.Append(Maths(a, a / 7.0)).Append(' ');
            foreach (float b in reals) s.Append(Singles(a, b).ToString("R")).Append(' ').Append(Compare(a, b)).Append(' ');
            s.Append('\n');
        }
        s.Append(Wide(ints)).Append(Wide(new int[3])).Append('\n');
        foreach (int a in ints) {
            s.Append(Has((Bits)a, Bits.B)).Append(Has((Bits)a, Bits.None)).Append(Has((Bits)a, Bits.High)).Append(HasMany((Bits)a, (Narrow)a, (Long)((long)a << 34), a)).Append(' ').Append(Boxes(a, a)).Append(' ');
            s.Append(Try(() => HasOther((Bits)a, Bits.A))).Append(Try(() => HasOther((Bits)a, Narrow.A))).Append(Try(() => HasOther((Bits)a, null))).Append(' ');
        }
        foreach (object o in new object[] { new Base(), new Derived(), "s", Bits.A, 1, new int[1], new uint[1], null }) s.Append(Try(() => Types(o))).Append(' ');
        s.Append(Shapes<int>()).Append(Shapes<Bits>()).Append(Shapes<string>()).Append(Shapes<Vec>()).Append(Shapes<nint>()).Append(Known()).Append(Try(() => Through<int, long>(3))).Append('\n');
        var node = new Node { V = 3, Next = new Node { V = 4 } };
        object text = "t";
        for (int i = -1; i < 6; i++) {
            int n = i;
            int[] arr = n == 5 ? null : new int[] { 5, 6, 7, 8 };
            s.Append(Try(() => Array(arr, n))).Append(' ').Append(Try(() => Refs(new object[3], n, n == 1 ? null : text))).Append(' ');
            s.Append(Try(() => Refs(new string[3], 1, n == 2 ? (object)1 : text))).Append(' ');
            s.Append(Try(() => Vecs(new Vec[] { new Vec(1, 2), new Vec(3, 4) }, n))).Append(' ').Append(Try(() => Span(new int[4], n))).Append(' ');
            s.Append(Nulls(n < 0 ? null : n < 3 ? node : node.Next)).Append(' ').Append(Try(() => Deref(n < 0 ? null : n < 3 ? node : node.Next))).Append(' ');
            Vec v = Pick(new Vec(n, 2), new Vec(3, n), n);
            s.Append(v.X).Append(',').Append(v.Y).Append(' ').Append(Tags("s" + n, n)).Append(tagged.N).Append(' ').Append(Walk(node)).Append(' ');
            s.Append(Bytes(new byte[] { 1, 2, 3, 4, 250, 6, 7, 8 }, n + 1)).Append(' ');
            s.Append(Try(() => Shape(n == 5 ? null : n == 4 ? new Circle { R = -1 } : n % 2 == 0 ? new Square { Side = n } : new Circle { R = n + 2 }, 2))).Append(' ');
            s.Append(Same(box, n == 1 ? box : n == 2 ? null : text)).Append(Same(null, n == 2 ? null : text)).Append('\n');
        }
        return s.ToString();
    }

    static int Main(string[] args) {
        string cold = All();
        for (int i = 0; i < 250; i++) All();
        string hot = All();
        string[] a = cold.Split('\n'), b = hot.Split('\n');
        for (int i = 0; i < a.Length; i++) {
            if (a[i] == b[i]) continue;
            string[] x = a[i].Split(' '), y = b[i].Split(' ');
            int k = 0;
            while (x[k] == y[k]) k++;
            Console.WriteLine("line " + i + " item " + k + ": " + x[k] + " hot: " + y[k]);
            return 1;
        }
        int other = -1;
        var t = new Thread(() => other = Statics(1) - plain - Text.Length - Limit - 1);
        t.Start(); t.Join();
        foreach (string line in a) {
            uint h = 17;
            foreach (char c in line) h = h * 31 + c;
            Console.WriteLine(h);
        }
        Console.WriteLine(other);
        if (args.Length > 0) Console.WriteLine(cold);
        return 0;
    }
}
"#;

#[test]
fn hot_code_does_what_the_interpreter_does() {
    let Some(dll) = dotnet::build("cil-native-code", SOURCE) else { return };
    let mut expected = None;
    for mode in ["off", "traces", "on"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(240));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
        let expected = expected.get_or_insert_with(|| r.stdout.clone());
        assert!(*expected == r.stdout, "{mode}\n{}\n---- off\n{expected}", r.stdout);
    }
}
