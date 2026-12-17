//! Managed API contracts over the shared counted heap. The producer methods
//! return before collection so their conservative VM frame roots have gone.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn exercise(source: &str) {
    let Some(dll) = dotnet::build("cil-gc-handles", source) else {
        return;
    };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn unbox_any_copies_reference_fields_before_releasing_temporary_box() {
    exercise(r#"
using System;
using System.Runtime.CompilerServices;
struct Packet { public int[] Buffer; }
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Read<T>(T arg) {
        var packet = (Packet)(ValueType)(object)arg!;
        var optional = (Packet?)(object)arg!;
        GC.Collect();
        return packet.Buffer[0] + optional.Value.Buffer[0];
    }
    static int Main() {
        for (int i = 1; i < 40; ++i) {
            var p = new Packet { Buffer = new[] { i } };
            if (Read<Packet?>(p) != 2 * i || Read(p) != 2 * i) return 1;
        }
        return 0;
    }
}
"#);
}

#[test]
fn short_and_long_weak_handles_observe_different_resurrection_points() {
    exercise(r#"
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

sealed class Receiver {
    public static Receiver? Saved;
    public static int Calls;
    ~Receiver() { Saved = this; ++Calls; }
}
class Program {
    static WeakReference shortRef = null!;
    static WeakReference<Receiver> longRef = null!;
    static GCHandle shortHandle, longHandle;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Make() {
        var target = new Receiver();
        shortRef = new WeakReference(target);
        longRef = new WeakReference<Receiver>(target, trackResurrection: true);
        shortHandle = GCHandle.Alloc(target, GCHandleType.Weak);
        longHandle = GCHandle.Alloc(target, GCHandleType.WeakTrackResurrection);
        GC.KeepAlive(target);
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Resurrected() {
        GC.Collect();
        GC.WaitForPendingFinalizers();
        if (Receiver.Calls != 1 || Receiver.Saved == null) return false;
        if (shortRef.IsAlive || shortHandle.Target != null) return false;
        if (!longRef.TryGetTarget(out var live) || live != Receiver.Saved) return false;
        if (longHandle.Target != live) return false;
        shortRef.Target = live;
        shortHandle.Target = live;
        return shortRef.Target == live && shortHandle.Target == live;
    }
    static int Main() {
        Make();
        if (!Resurrected()) return 1;
        Receiver.Saved = null;
        GC.Collect();
        GC.WaitForPendingFinalizers();
        if (Receiver.Calls != 1 || shortRef.IsAlive || longRef.TryGetTarget(out _)) return 2;
        if (shortHandle.Target != null || longHandle.Target != null) return 3;
        shortHandle.Free();
        longHandle.Free();
        return 0;
    }
}
"#);
}

#[test]
fn normal_and_pinned_handles_keep_a_dependent_alive_until_release() {
    exercise(r#"
using System;
using System.Runtime;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

class Program {
    static DependentHandle pair;
    static GCHandle normal, pinned;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Make() {
        byte[] key = { 7 };
        pair = new DependentHandle(key, new object());
        normal = GCHandle.Alloc(key);
        pinned = GCHandle.Alloc(key, GCHandleType.Pinned);
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Retained() {
        GC.Collect();
        var old = pair.Dependent;
        if (old == null || pair.Target != normal.Target) return false;
        normal.Free();
        GC.Collect();
        var replacement = new object();
        pair.Dependent = replacement;
        var both = pair.TargetAndDependent;
        return both.Target == pinned.Target && both.Dependent == replacement && old != replacement;
    }
    static int Main() {
        Make();
        if (!Retained()) return 1;
        pinned.Free();
        GC.Collect();
        if (pair.Target != null || pair.Dependent != null) return 2;
        pair.Dispose();
        if (pair.IsAllocated) return 3;
        var root = new object();
        var other = new DependentHandle(root, new object());
        other.Target = null;
        if (other.Target != null || other.Dependent != null) return 4;
        other.Dispose();
        GC.KeepAlive(root);
        return 0;
    }
}
"#);
}

#[test]
fn conditional_weak_table_retains_a_chain_only_while_the_key_is_rooted() {
    exercise(r#"
using System;
using System.Runtime.CompilerServices;

sealed class Node { public Node? Link; }
class Program {
    static ConditionalWeakTable<Node, Node> table = new();
    static WeakReference<Node> tail = null!;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Follow() {
        var root = new Node();
        Populate(root);
        GC.Collect();
        if (!table.TryGetValue(root, out var first) || !table.TryGetValue(first, out var last)) return false;
        return tail.TryGetTarget(out var live) && live == last && live.Link == root;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Populate(Node root) {
        var first = new Node();
        var last = new Node { Link = root };
        tail = new WeakReference<Node>(last);
        table.Add(first, last);
        table.Add(root, first);
    }
    static int Main() {
        if (!Follow()) return 1;
        GC.Collect();
        GC.KeepAlive(table);
        return tail.TryGetTarget(out _) ? 2 : 0;
    }
}
"#);
}
