//! Private array storage, derived spans and cases that require a real array.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::{extops, generics::GenericArgs, metadata::Universe, translate, Runtime};
use std::time::Duration;

#[test]
fn counted_heap_usage_distinguishes_private_and_returned_arrays() {
    let Some(dll) = dotnet::build("cil-array-accounting", r#"
using System;
using System.Runtime.CompilerServices;

class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Work(object token, int n) {
        int[] numbers = new int[26];
        object[] slots = new object[5];
        numbers[24] = n;
        slots[3] = token;
        GC.Collect();
        int result = numbers[24] + numbers.Length + slots.Length;
        return ReferenceEquals(slots[3], token) ? result : -1;
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int[] Returned() => new int[26];

    static int Main() {
        object token = new object();
        if (Work(token, 1) != 32 || Returned().Length != 26) return 1;
        long start = GC.GetAllocatedBytesForCurrentThread();
        if (Work(token, 8) != 39) return 2;
        long after = GC.GetAllocatedBytesForCurrentThread();
        if (after != start) return 3;
        var a = Returned();
        if (GC.GetAllocatedBytesForCurrentThread() <= after) return 4;
        GC.KeepAlive(a);
        return 0;
    }
}
"#) else { return };
    // The GC counters measure a runtime's allocation decisions. CoreCLR
    // may choose different locations depending on build and tier.
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[test]
fn private_elements_and_span_owners_survive_collection() {
    let Some(dll) = dotnet::build("cil-private-arrays", r#"
using System;
using System.Runtime.CompilerServices;

class Program {
    sealed class Cell {
        public readonly int Number;
        public Cell(int n) { Number = n; }
    }
    struct Pair {
        public int Value;
        public int[] A, B;
    }

    static int ThroughStruct(int n) {
        int[] first = new int[10], second = new int[12];
        first[3] = n;
        second[4] = n + 1;
        var pair = new Pair { Value = 11, A = first, B = second };
        GC.Collect();
        return pair.Value + pair.A[3] + pair.B[4];
    }
    static Pair EscapeStruct() {
        int[] a = new int[8];
        a[3] = 4;
        return new Pair { Value = 5, A = a, B = a };
    }
    static ref int EscapeFieldAddress() {
        int[] a = new int[8];
        a[3] = 4;
        var pair = new Pair { Value = 5, A = a };
        return ref pair.A[3];
    }
    static int[] EscapeField() {
        int[] a = new int[8];
        a[3] = 6;
        var pair = new Pair { Value = 5, A = a };
        return pair.A;
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Numbers(int value) {
        var a = new int[29];
        a[28] = value;
        var b = a;
        b[4] = a[28] + 1;
        GC.Collect();
        return b[28] + a[4] + a[3] + b.Length;
    }

    static int Narrow(int value) {
        var bytes = new byte[8];
        var shorts = new short[9];
        bytes[7] = (byte)value;
        shorts[1] = (short)value;
        return bytes[7] + shorts[1];
    }

    static int KeepReference(int value) {
        var slots = new object[19];
        slots[16] = new Cell(value);
        GC.Collect();
        slots[3] = slots[16];
        slots[16] = null;
        GC.Collect();
        return ((Cell)slots[3]).Number;
    }

    static int Strings() {
        string[] labels = new string[12];
        labels[7] = "present";
        GC.Collect();
        return labels[7].Length + labels.Length;
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Consume<T>(T value) { }
    static int Generic<T>() {
        var a = new T[17];
        T value = a[8];
        GC.Collect();
        Consume(value);
        return a.Length;
    }

    static int SpanCopy(int i) {
        Span<int> first = new int[35];
        first[i] = 27;
        Span<int> second = first;
        second[2] = 11;
        return first[2] + second[i] + first.Length;
    }

    static int Existing(int[]? original) {
        Span<int> span = original ?? new int[37];
        span[9] = 25;
        return span[9] + span[30];
    }

    static int GenericSpan<T>() {
        Span<T> span = new T[23];
        Consume(span[0]);
        return span.Length;
    }

    static int SpanReference() {
        Span<object> items = new object[13];
        items[10] = new Cell(38);
        GC.Collect();
        return ((Cell)items[10]).Number;
    }

    static int DynamicIndex(int i) {
        var a = new int[7];
        a[i] = 4;
        return a[6];
    }
    static int InvalidIndex() => (new int[5])[5];
    static int VariableSize(int n) => new long[n].Length;
    static int Large() => new int[2048].Length;
    static int[] Escape() => new int[4];
    static Span<int> ReturnSpan() => new int[24];

    static object? published;
    static void Publish(object value) { published = value; }
    static void EscapeAlias() {
        int[] a = new int[12];
        int[] copy = a;
        copy[9] = 8;
        Publish(a);
    }
    static void Covariant(object value) {
        object[] a = new string[12];
        a[7] = value;
    }
    static void Bump(ref int n) { n++; }
    static int EscapeByRef() {
        var a = new int[4];
        Bump(ref a[2]);
        return a[2];
    }
    static int EscapeSpanByRef() {
        Span<int> a = new int[8];
        Bump(ref a[3]);
        return a[3];
    }
    static int Loop(int n) {
        int sum = 0;
        for (int i = 0; i < n; ++i) {
            var fresh = new int[4];
            sum += fresh[2];
            fresh[2] = i;
        }
        return sum;
    }

    static int Main() {
        if (Numbers(3) != 36 || Numbers(-7) != 16 || Narrow(-1) != 254) return 1;
        if (KeepReference(101) != 101 || Strings() != 19) return 2;
        if (Generic<int>() != 17 || Generic<string>() != 17) return 3;
        if (SpanCopy(30) != 73 || SpanReference() != 38) return 4;
        if (GenericSpan<string>() != 23 || GenericSpan<int>() != 23) return 5;
        int[] original = new int[37];
        original[30] = 5;
        if (Existing(null) != 25 || Existing(original) != 30 || original[9] != 25) return 6;
        if (DynamicIndex(6) != 4 || VariableSize(13) != 13 || Large() != 2048) return 7;
        if (Escape().Length != 4 || EscapeByRef() != 1 || EscapeSpanByRef() != 1) return 8;
        EscapeAlias();
        GC.Collect();
        if (((int[])published!)[9] != 8 || Loop(5) != 0) return 9;
        Span<int> escaped = ReturnSpan();
        escaped[17] = 19;
        GC.Collect();
        if (escaped[17] != 19) return 10;
        try { Covariant(new object()); return 11; } catch (ArrayTypeMismatchException) { }
        try { InvalidIndex(); return 12; } catch (IndexOutOfRangeException) { }
        try { DynamicIndex(-1); return 13; } catch (IndexOutOfRangeException) { }
        try { SpanCopy(35); return 14; } catch (IndexOutOfRangeException) { }
        try { VariableSize(-1); return 15; } catch (OverflowException) { }
        if (ThroughStruct(6) != 24) return 16;
        var pair = EscapeStruct();
        ref int field = ref EscapeFieldAddress();
        GC.Collect();
        if (!ReferenceEquals(pair.A, pair.B) || pair.A[3] != 4 || field != 4 || EscapeField()[3] != 6) return 17;
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let def = universe.find_in(asm, "", "Program").unwrap();
    let mut rt = Runtime::new(universe);
    let ty = rt.ts.type_from_def(def).unwrap();
    let mut check = |name: &str, elem: Option<&'static str>, heap: bool| {
        let method = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == name).unwrap();
        let mut args = GenericArgs::default();
        if let Some(t) = elem {
            args.method.push(rt.ts.known_type(t).unwrap());
        }
        let proto = translate::translate_in(&mut rt, method, args).unwrap();
        let newarr = proto.insns().any(|(_, i)| i.opcode() == extops::NEWARR);
        assert_eq!(newarr, heap, "{name} {elem:?}");
    };
    for name in ["Numbers", "Narrow", "KeepReference", "Strings", "SpanCopy", "Existing", "SpanReference", "ThroughStruct"] {
        check(name, None, false);
    }
    for name in ["Generic", "GenericSpan"] {
        for elem in ["System.Int32", "System.String"] {
            check(name, Some(elem), false);
        }
    }
    for name in [
        "DynamicIndex", "InvalidIndex", "VariableSize", "Large", "Escape", "ReturnSpan", "EscapeAlias",
        "Covariant", "EscapeByRef", "EscapeSpanByRef", "Loop", "EscapeStruct", "EscapeFieldAddress", "EscapeField",
    ] {
        check(name, None, true);
    }
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}
