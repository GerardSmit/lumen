//! A managed collection must keep the entire receiver graph alive until
//! the cooperative thread executes its finalizers.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

#[test]
fn array_store_temporaries_do_not_root_objects_in_later_calls() {
    let Some(dll) = dotnet::build("cil-array-finalization", r#"
using System;
using System.Runtime.CompilerServices;

sealed class Entry {
    public const int Length = 9;
    public static readonly Entry[,] Board = new Entry[Length, 1];
    public static int Finalized;
    public readonly int Index;
    public int Value;
    public int Round;

    [MethodImpl(MethodImplOptions.NoInlining)]
    public Entry(int i) { Index = i; Value = i; }

    ~Entry() {
        Finalized++;
        if (++Round <= 2) {
            Board[Index, 0] = this;
            GC.ReRegisterForFinalize(this);
        }
    }
}

class Program {
    static void Drain() {
        GC.Collect();
        GC.WaitForPendingFinalizers();
        GC.Collect();
    }

    // Alternate a wide array store and a smaller constructor call.
    // Only Board keeps the entries alive when this method returns.
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Populate() {
        for (int i = 0; i < Entry.Length; ++i)
            Entry.Board[i, 0] = new Entry(i);
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Remove(int round) {
        for (int i = 0; i < Entry.Length; ++i) {
            if (Entry.Board[i, 0] == null || Entry.Board[i, 0].Index != i ||
                Entry.Board[i, 0].Value != 100 * round + i ||
                Entry.Board[i, 0].Round != round) return false;
        }
        // A live interior pointer must retain its owner across a callback
        // and collection, even when the last array reference was removed.
        ref int held = ref Entry.Board[0, 0].Value;
        Entry.Board[0, 0] = null;
        Drain();
        if (held != 100 * round || Entry.Finalized != round * Entry.Length) return false;
        held += 100;
        for (int i = 1; i < Entry.Length; ++i) {
            Entry.Board[i, 0].Value += 100;
            Entry.Board[i, 0] = null;
        }
        return true;
    }

    static int Main() {
        Populate();
        // Never keep a reference to an Entry in the collecting caller.
        // The helper frame, including its byref, is gone before Drain.
        for (int round = 0; round < 3; ++round) {
            if (!Remove(round)) return 1 + round;
            Drain();
            if (Entry.Finalized != (round + 1) * Entry.Length) return 4 + round;
        }
        return Entry.Board[0, 0] == null ? 0 : 7;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}{}", run.stdout, run.stderr);
    }
}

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
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}
