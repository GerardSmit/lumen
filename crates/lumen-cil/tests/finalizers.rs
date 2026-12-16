//! A managed collection must keep the entire receiver graph alive until
//! the cooperative thread executes its finalizers.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

#[test]
fn pending_finalizers_respect_roots_cycles_and_resurrection() {
    let Some(dll) = dotnet::build(
        "cil-finalization",
        r#"
using System;
using System.Runtime.CompilerServices;
class Child { public int N; }
class Tracked {
    public static int Count;
    public static Tracked Saved;
    public Child Data;
    public Tracked Link;
    public Tracked(int n) { Data = new Child { N = n }; }
    ~Tracked() {
        Count += Data.N;
        if (Data.N == 8) {
            Saved = this;
            Data.N = 16;
            GC.ReRegisterForFinalize(this);
            GC.Collect();
        }
    }
}
class Derived : Tracked { public Derived(int n) : base(n) {} }
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Make(int n) {
        var a = new Derived(n);
        if (n != 1) a.Link = a;
        if (n == 2 || n == 4) GC.SuppressFinalize(a);
        if (n == 4) GC.ReRegisterForFinalize(a);
        GC.Collect();
        GC.WaitForPendingFinalizers();
        if (a.Data.N != n) throw new Exception();
        GC.KeepAlive(a);
    }
    static void Drain() { GC.Collect(); GC.WaitForPendingFinalizers(); }
    static int Main() {
        Make(1);
        if (Tracked.Count != 0) return 1;
        Drain();
        if (Tracked.Count != 1) return 2;
        Make(2); Drain();
        if (Tracked.Count != 1) return 3;
        Make(4); Drain(); Drain();
        if (Tracked.Count != 5) return 4;
        Make(8); Drain(); Drain();
        if (Tracked.Count != 13 || Tracked.Saved == null) return 5;
        Tracked.Saved = null;
        Drain(); Drain();
        return Tracked.Count == 29 ? 0 : 6;
    }
}
"#,
    ) else {
        return;
    };
    for mode in ["off", "eager", "traces"] {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}
