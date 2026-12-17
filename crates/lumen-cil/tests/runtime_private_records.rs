//! Allocation accounting is a Lumen optimization assertion. Heap fallback
//! and managed side effects can also be compared directly with CoreCLR.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn check(source: &str, reference: bool) {
    let Some(dll) = dotnet::build("cil-private-records", source) else { return };
    if reference {
        dotnet::assert_reference(&dll);
    }
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}\n{}", run.stdout, run.stderr);
    }
}

#[test]
fn direct_fields_addresses_and_counted_aliases_stay_in_the_frame() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

class Pair {
    public int X, Y;
    public int First => X;
    public Pair(int x, int y) { X = x; Y = y; }
}
class Payload {
    public int Value;
    public Payload(int i) { Value = i; }
}
sealed class Node : Pair {
    public object Item;
    public Node(int x, object item, int y) : base(y, x) { Item = item; }
}
struct Part { public int A, B; }
struct Body { public int A, B; public Part Tail; }
class Packet {
    public Body Data;
    public Packet(int a, int b) {
        Data.A = a; Data.B = b;
        Data.Tail.A = b; Data.Tail.B = a;
    }
}
struct Slot { public Payload Item; }
class Container {
    public Slot Slot;
    public Container(Payload item) { Slot.Item = item; }
}
class Program {
    static Payload replacement = new Payload(19);

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Fields(int a, int b) {
        var p = new Packet(a, b);
        GC.Collect();
        return p.Data.A + p.Data.B + 2 * p.Data.Tail.A + 3 * p.Data.Tail.B;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Address(int a, int b) {
        var p = new Packet(a, b);
        GC.Collect();
        ref int n = ref p.Data.Tail.A;
        return n;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Snapshot(Payload initial) {
        var c = new Container(initial);
        var old = c.Slot;
        c.Slot.Item = replacement;
        GC.Collect();
        return old.Item.Value * 10 + c.Slot.Item.Value;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Alias(int x, int y, Payload initial) {
        var a = new Node(x, initial, y);
        var b = a;
        GC.Collect();
        int old = ((Payload)a.Item).Value;
        b.Item = replacement;
        Pair parent = b;
        parent.X = x;
        a.Y = y;
        GC.Collect();
        return 100 * a.First + 10 * b.Y + ((Payload)a.Item).Value + old;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int BaseAddress(int x, int y) {
        var node = new Node(x, null!, y);
        GC.Collect();
        ref int n = ref node.X;
        return n;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Payload Make(int value) => new Payload(value);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Root(int value) {
        // The only owner of the newly allocated payload is the field
        // inside the nested struct. The enclosing class need not escape.
        var c = new Container(Make(value));
        GC.Collect();
        return c.Slot.Item.Value;
    }
    static int Main() {
        var initial = new Payload(11);
        if (Fields(2, 3) != 17 || Address(2, 3) != 3 || Alias(2, 3, initial) != 260) return 1;
        if (BaseAddress(2, 3) != 3 || Root(4) != 4 || Snapshot(initial) != 129) return 2;
        long before = GC.GetAllocatedBytesForCurrentThread();
        if (Fields(5, 7) != 41 || Address(5, 7) != 7) return 3;
        if (GC.GetAllocatedBytesForCurrentThread() != before) return 4;
        if (Alias(5, 7, initial) != 600 || BaseAddress(5, 7) != 7 || Snapshot(initial) != 129) return 5;
        if (GC.GetAllocatedBytesForCurrentThread() != before) return 6;
        Payload control = Make(21);
        long after = GC.GetAllocatedBytesForCurrentThread();
        if (after <= before || Root(23) != 23) return 7;
        if (GC.GetAllocatedBytesForCurrentThread() - after != after - before) return 8;
        GC.KeepAlive(control);
        return 0;
    }
}
"#, false);
}

#[test]
fn published_records_interiors_and_effectful_constructors_keep_heap_semantics() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

class Cell {
    public int Number;
    public Cell? Next;
    public Cell(int n) { Number = n; }
}
class SideEffect {
    public int Number;
    public SideEffect(int n) {
        Number = n;
        Program.Count++;
        if (n < 0) throw new ArgumentException();
    }
}
class Derived : SideEffect { public Derived(int n) : base(n) {} }
class Initializer {
    static Initializer() { Program.Count += 10; }
    public int Number;
    public Initializer(int n) { Number = n; }
}
class Program {
    public static int Count;
    static Cell? saved;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Escape(int n) {
        var c = new Cell(n);
        return ref c.Number;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Publish(int n) {
        var c = new Cell(n);
        var alias = c;
        alias.Next = c;
        saved = alias;
        return c.Number;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Write(ref int x) { x = 33; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Mutate(int n) {
        var c = new Cell(n);
        Write(ref c.Number);
        return c.Number;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Effect(int n) => new Derived(n).Number;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Init(int n) => new Initializer(n).Number;

    static int Main() {
        ref int first = ref Escape(8);
        ref int second = ref Escape(9);
        GC.Collect();
        first = 41;
        if (first != 41 || second != 9) return 1;
        if (Publish(17) != 17) return 2;
        GC.Collect();
        if (saved == null || !ReferenceEquals(saved, saved.Next) || saved.Number != 17) return 3;
        saved.Next = null;
        if (Mutate(7) != 33) return 4;
        if (Effect(5) != 5 || Count != 1) return 5;
        try { Effect(-1); return 6; }
        catch (ArgumentException) {}
        if (Count != 2 || Init(1) != 1 || Init(2) != 2 || Count != 12) return 7;
        return 0;
    }
}
"#, true);
}
