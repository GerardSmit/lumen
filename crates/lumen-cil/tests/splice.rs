//! Hot methods run their callees in place (`lumen_vm`'s spliced prototypes). Each scenario runs
//! cold, then after its methods are hot, and must not tell the difference.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

use lumen_cil::{metadata::Universe, Runtime};
use lumen_vm::bytecode::{Callee, Lang, Op};

const SOURCE: &str = r#"
using System;
using System.Runtime.CompilerServices;
using System.Text;

struct Vec { public float X, Y; public Vec(float x, float y) { X = x; Y = y; } }
struct Tagged { public string Name; public Vec At; }
class Box { public int N; public Box Next; }

class P {
    static int calls;

    static int Clamp(int v, int lo, int hi) { if (v < lo) return lo; if (v > hi) return hi; return v; }
    static int Twice(int v) { v += v; return v; }
    static int Nested(int a, int b) => Clamp(Twice(a) - b, Clamp(b, 0, 3), Twice(Clamp(a, 1, 50)));
    static int Swap(int a, int b) => a * 10 + b;
    static int Aliased(int a, int b) { a = Swap(b, a); b = Swap(a, b); a = Swap(a, a); return a + b; }
    static int Sum(int n) { int s = 0; for (int i = 1; i <= n; i++) { if (i % 7 == 0) continue; s += Twice(i); } return s; }
    static int Loops(int n) { int t = 0; for (int i = 0; i < 4; i++) t = t * 3 + Sum(n + i); return t; }

    static Vec Add(Vec a, Vec b) => new Vec(a.X + b.X, a.Y + b.Y);
    static Vec Scale(Vec a, float k) { a.X *= k; a.Y *= k; return a; }
    static float Structs(float x) {
        var v = new Vec(x, 1);
        var w = Add(Scale(v, 2), v);
        for (int i = 0; i < 3; i++) w = Add(w, Scale(w, 0.5f));
        return w.X * 100 + w.Y + v.X;
    }
    static Tagged Name(string s, Vec at) { var t = new Tagged(); t.Name = s + "!"; t.At = at; return t; }
    static string Managed(string s) {
        var a = Name(s, new Vec(1, 2));
        var b = a;
        b.Name = Name(b.Name, b.At).Name;
        return a.Name + b.Name + b.At.Y;
    }
    static ref int Slot(Box b) => ref b.N;
    static int Refs(int n) { var b = new Box(); Slot(b) = n; Slot(b) += 2; ref int r = ref Slot(new Box { N = n }); r++; return b.N * 100 + r; }
    static Box Tail(Box b) { while (b.Next != null) b = b.Next; return b; }
    static int Chain(int n) {
        Box head = new Box { N = n };
        for (int i = 0; i < 3; i++) Tail(head).Next = new Box { N = n + i };
        int s = 0;
        for (Box b = head; b != null; b = b.Next) s = s * 2 + b.N;
        return s;
    }

    static int Element(int[] a, int i) => a[i];
    static int Checked(int a, int b) => checked(a * b);
    static int Throws(int[] a, int i) { int x = Element(a, i); return Checked(x, 1 << 20) + 1; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Opaque(int[] a, int i) { calls++; return Throws(a, i); }
    static int Outer(int[] a, int i) => Opaque(a, i) + 1;
    static string Caught(int[] a, int i) {
        int local = 5;
        try { local = Outer(a, i); return "value " + local; }
        catch (IndexOutOfRangeException e) { return local + Trace(e); }
        catch (OverflowException e) when (Twice(local) == 10) { return "filtered " + local + Trace(e); }
        finally { calls += Twice(local) & 1; }
    }
    static string Trace(Exception e) => e.GetType().Name + "\n" + e.StackTrace;
    static void Void(Box b) { if (b.N > 3) return; b.N++; }
    static int Effects(int n) { var b = new Box { N = n }; Void(b); Void(b); Void(b); return b.N; }
    static long Wide(long a, double d, byte c) => a * (long)d + c;
    static long Mixed(int n) => Wide(n, n * 1.5, (byte)(n * 77)) ^ Wide(-n, 2.9, 255);
    static int Depth(int n) => n == 0 ? 0 : 1 + Depth(n - 1);
    static int Even(int n) => n == 0 ? 1 : Odd(n - 1);
    static int Odd(int n) => n == 0 ? 0 : Even(n - 1);

    static string All() {
        var s = new StringBuilder();
        var a = new int[] { 1, 5000, -3 };
        for (int i = -3; i < 60; i += 9) {
            s.Append(Nested(i, i / 2)).Append(' ').Append(Aliased(i, 3)).Append(' ').Append(Loops(i)).Append(' ');
            s.Append(Structs(i)).Append(' ').Append(Refs(i)).Append(' ').Append(Chain(i)).Append(' ');
            s.Append(Effects(i)).Append(' ').Append(Mixed(i)).Append('\n');
        }
        s.Append(Managed("x")).Append(Depth(30)).Append(Even(9)).Append(Odd(9)).Append('\n');
        for (int i = -1; i < 4; i++) s.Append(Caught(a, i)).Append('\n');
        return s.ToString();
    }

    static int Main() {
        string cold = All();
        for (int i = 0; i < 1500; i++) if (All().Length != cold.Length) { Console.WriteLine(i); break; }
        string hot = All();
        if (cold != hot) { Console.WriteLine(cold); Console.WriteLine("---- hot"); Console.WriteLine(hot); return 1; }
        if (!cold.Contains("P.Element") || !cold.Contains("P.Checked") || !cold.Contains("P.Opaque")) return 2;
        return 0;
    }
}
"#;

#[test]
fn hot_methods_keep_their_results_and_stack_traces() {
    let Some(dll) = dotnet::build("cil-splice", SOURCE) else { return };
    for mode in ["off", #[cfg(feature = "jit")] "traces", #[cfg(feature = "jit")] "on"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(120));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}

#[test]
fn only_eligible_callees_lose_their_frame() {
    let Some(dll) = dotnet::build("cil-splice-choice", r#"
using System;
using System.Runtime.CompilerServices;
using System.Runtime.Intrinsics;
using System.Runtime.Intrinsics.X86;
[Flags] enum Bits { A = 1, B = 2 }
class P {
    static int Twice(int v) { v += v; return v; }
    static int Clamp(int v, int lo, int hi) { if (v < lo) return lo; if (v > hi) return hi; return v; }
    static int Nested(int a, int b) => Clamp(Twice(a) - b, Clamp(b, 0, 3), Twice(Clamp(a, 1, 50)));
    static int Deep(int a) => Nested(a, Nested(a, 2)) + 1;
    static int Guarded(int a) { try { return Deep(a); } catch (OverflowException) { return 1; } }
    static int Region(int a) => Guarded(a) + 1;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Opaque(int a) => a + 1;
    static int Outer(int a) => Opaque(a) + 1;
    static int Cold(int a) { if (a < 0) return Guarded(a); return a; }
    static int Depth(int n) => n == 0 ? 0 : 1 + Depth(n - 1);
    static int Wide(int a) { if (Vector128.IsHardwareAccelerated && a > 2) return Opaque(a); return Sse2.IsSupported ? Opaque(a) : a + 1; }
    static int Flags(Bits b, object o) => b.HasFlag(Bits.B) && o.GetType() == typeof(Bits) && typeof(int).IsPrimitive ? 1 : 2;
    static int sink;
    static int Once(int a) { int s = Twice(a); for (int i = 0; i < 40; i++) s += i ^ a; return s; }
    static int Rarely(int a) { int s = Twice(a); if (a % 500 == 0) s += Twice(s); return s; }
    static int Main() {
        int s = 0;
        for (int i = 0; i < 3000; i++) sink ^= Once(i) + Rarely(i) + Wide(i) + Flags((Bits)i, s);
        for (int i = 0; i < 3000; i++) s += Region(i) + Outer(i) + Cold(i) + Depth(i & 3);
        return s == 9306101 ? 0 : s;
    }
}
"#) else { return };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut rt = Runtime::new(universe);
    assert_eq!(rt.run_entry(asm).unwrap(), 0);
    let def = rt.ts.universe.find_in(asm, "", "P").unwrap();
    let ty = rt.ts.type_from_def(def).unwrap();
    let mut spliced = |name: &str| {
        let m = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == name).unwrap();
        let f = rt.method_value(m);
        let Callee::Closure(c) = Runtime::callee(&f) else { panic!("{name} never ran") };
        let calls = c.proto.insns().filter(|(_, i)| i.op() == Some(Op::Call)).count();
        (c.proto.inlined.is_some(), calls)
    };
    for name in ["Nested", "Deep", "Guarded", "Once"] {
        assert_eq!(spliced(name), (true, 0), "{name}");
    }
    // Branches for hardware the runtime never reports are not even translated.
    assert_eq!(spliced("Wide"), (false, 0));
    // Flag and type tests need neither boxes nor calls.
    assert_eq!(spliced("Flags"), (false, 0));
    // A warm function stays a call where the hot one rarely calls it.
    assert_eq!(spliced("Rarely"), (true, 1));
    for name in ["Region", "Outer", "Cold", "Depth"] {
        assert_eq!(spliced(name), (false, 1), "{name}");
    }
}
