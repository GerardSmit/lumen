//! Check actual code selection as well as output. A fallback to a normal
//! method call must not silently make a positive inlining test pass.
#[path = "support/dotnet.rs"]
mod dotnet;

#[test]
fn direct_expressions_and_value_constructors() {
    let Some(dll) = dotnet::build("cil-inline", r#"
using System;
using System.Runtime.CompilerServices;
struct Pair {
    public float A, B;
    public Pair(float a, float b) { A = a; B = b; }
    public static Pair Scale(Pair v, float s) => new Pair(v.A * s, v.B * s);
    public float Sum() => A + B;
}
class Base {
    public virtual int Score() => 5;
}
class Child : Base {
    public override int Score() => 6;
}
class Initialized {
    static Initialized() { P.Seen++; }
    public static int Read(int v) => v + 1;
}
class P {
    public static int Seen;
    static int Affine(int a, int b) => a * 2 + b;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Keep(int a) => a + 1;
    static int Main() {
        var p = new Pair(2, 4);
        var q = Pair.Scale(p, 3);
        Base child = new Child();
        int n = Affine(5, 5);
        if (q.Sum() != 18 || p.Sum() != 6 || n != 15) return 1;
        if (Keep(2) != 3 || child.Score() != 6) return 2;
        if (Initialized.Read(2) != 3 || Seen != 1) return 3;
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "traces", "eager"] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_lumen-cil"))
            .arg(&dll).env("LUMEN_CIL_DISASM", "1").env("LUMEN_VM_JIT", mode)
            .output().unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{mode}: {log}");
        if mode == "off" {
            for name in ["P::Main", "P::Keep", "Child::Score", "Initialized::Read"] {
                assert!(log.contains(&format!("== {name}")), "expected call to {name}: {log}");
            }
            for name in ["Pair::Scale", "Pair::Sum", "Pair::.ctor", "P::Affine"] {
                assert!(!log.contains(&format!("== {name}")), "expected {name} inlined: {log}");
            }
        }
    }
}
