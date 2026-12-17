//! Managed allocation accounting through the public .NET GC APIs.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

#[test]
fn allocation_counters_include_inline_and_external_bodies() {
    let source = r#"
using System;
using System.Runtime.CompilerServices;

class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static byte[] Bytes(int n) => new byte[n];
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Cached(int n) {
        Func<int, int> f = x => x + 1;
        return f(n);
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Func<int, int> Capture(int n) => x => x + n;

    record Reading(int Count, long Offset, Guid Token);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static long Distance(int x, long y) {
        var r = new Reading(x, y, default);
        return r.Count + r.Offset;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Values(int x) {
        object item = new Guid(x, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11);
        Consume(42);
        Consume((Guid)item);
        Consume((Guid)item);
        return x;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Consume<T>(T value) { }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Optional(object? token) {
        if (token == null)
            token = new Guid();
        Consume((Guid)token);
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static string? OnDemand(bool needed) => needed ? "\ud800\0\udfffxyz" : null;

    static int Main() {
        // Warm the methods and lazy static delegate cache before sampling.
        if (Bytes(1).Length != 1 || Cached(2) != 3 || Capture(3)(4) != 7) return 1;
        if (Distance(2, 10) != 12 || Values(4) != 4) return 8;
        Optional(null);
        long before = GC.GetAllocatedBytesForCurrentThread();
        if (OnDemand(false) != null || GC.GetAllocatedBytesForCurrentThread() != before) return 11;
        string? text = OnDemand(true);
        long start = GC.GetAllocatedBytesForCurrentThread();
        // A non-frozen string has six UTF-16 code units plus the NUL and header.
        if (text == null || text.Length != 6 || start - before != LITERAL_BYTES) return 12;
        if (!ReferenceEquals(text, OnDemand(true)) || GC.GetAllocatedBytesForCurrentThread() != start) return 13;
        Optional(null);
        if (Distance(5, 12) != 17 || Values(9) != 9) return 9;
        if (GC.GetAllocatedBytesForCurrentThread() != start) return 10;
        if (Cached(42) != 43 || GC.GetAllocatedBytesForCurrentThread() != start) return 2;
        byte[] small = Bytes(13);
        long afterSmall = GC.GetAllocatedBytesForCurrentThread();
        // Managed arrays have a 24-byte header and eight-byte alignment.
        if (afterSmall - start != 40) return 3;
        byte[] large = Bytes(4097);
        long afterLarge = GC.GetAllocatedBytesForCurrentThread();
        if (afterLarge - afterSmall != 4128) return 4;
        var captured = Capture(7);
        long end = GC.GetAllocatedBytesForCurrentThread();
        if (end <= afterLarge || captured(8) != 15) return 5;
        if (GC.GetTotalAllocatedBytes(false) < end || GC.GetTotalAllocatedBytes(true) < end) return 6;
        GC.Collect();
        if (GC.GetAllocatedBytesForCurrentThread() < end || GC.GetTotalMemory(false) < 4168) return 7;
        GC.KeepAlive(small);
        GC.KeepAlive(large);
        return 0;
    }
}
"#.replace("LITERAL_BYTES", if cfg!(feature = "frozen-literals") { "0" } else { "40" });
    let Some(dll) = dotnet::build("cil-gc-allocations", &source) else { return };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[test]
fn literal_code_units_identity_and_interning_match_coreclr() {
    let Some(dll) = dotnet::build("cil-intern", r#"
using System;
using System.Runtime.CompilerServices;

class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static string Get(int i) {
        if (i == 0) return "\ud800\0\udfff";
        if (i == 1) return "\ud801\0\udfff";
        return "\ufffd\0\ufffd";
    }
    static int Main() {
        string a = Get(0), b = Get(1), replacement = Get(2);
        if (a.Length != 3 || a[0] != 0xd800 || a[1] != 0 || a[2] != 0xdfff) return 1;
        if (a == b || a == replacement || b == replacement) return 2;
        if (!ReferenceEquals(a, string.Intern(new string(new char[]{ (char)0xd800, (char)0, (char)0xdfff })))) return 3;
        var first = new string((char)0x2618, 41);
        var other = new string((char)0x2618, 41);
        if (string.IsInterned(first) != null || ReferenceEquals(first, other)) return 4;
        if (!ReferenceEquals(first, string.Intern(first))) return 5;
        GC.Collect();
        if (!ReferenceEquals(first, string.IsInterned(other)) || !ReferenceEquals(first, string.Intern(other))) return 6;
        if (!ReferenceEquals(a, Get(0)) || !ReferenceEquals(b, Get(1))) return 7;
        try { string.Intern(null!); return 8; } catch (ArgumentNullException) {}
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[cfg(feature = "frozen-literals")]
#[test]
fn literal_keys_keep_dependents_live_without_charge_to_the_allocating_thread() {
    let Some(dll) = dotnet::build("cil-frozen", r#"
using System;
using System.Runtime;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static string Late() => "frozen\x0000string-\u2603";
    static DependentHandle table;
    static GCHandle weak;
    static object?[] slots = new object?[1];
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Init() {
        long before = GC.GetAllocatedBytesForCurrentThread();
        var key = Late();
        long next = GC.GetAllocatedBytesForCurrentThread();
        if (next != before) return 1;
        string created = new string('b', 66);
        if (GC.GetAllocatedBytesForCurrentThread() <= next || created.Length != 66) return 2;
        var owner = new object();
        table = new DependentHandle(key, owner);
        weak = GCHandle.Alloc(key, GCHandleType.Weak);
        slots[0] = key;
        return 0;
    }
    static int Main() {
        int rc = Init();
        if (rc != 0) return rc;
        for (int i = 0; i < 4; i++) {
            GC.Collect();
            if (weak.Target != slots[0] || table.Target != Late() || table.Dependent == null) return 3;
            slots[0] = null;
            if (weak.Target != Late() || (string.Intern(Late()) != Late())) return 4;
            slots[0] = Late();
        }
        table.Dispose();
        weak.Free();
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}
