//! Managed pointers and structure marshalling remain independent of native code generation.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn exercise(cache: &str, src: &str) {
    let Some(dll) = dotnet::build(cache, src) else { return };
    compare(&dll);
}

fn compare(dll: &std::path::Path) {
    for &mode in dotnet::ENTRY_MODES {
        let run = dotnet::run(dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[test]
fn task_memory_and_nested_native_strings_round_trip() {
    let Some(dll) = dotnet::build("cil-task-memory", r#"
using System;
using System.Runtime.InteropServices;
[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
struct Name { [MarshalAs(UnmanagedType.LPWStr)] public string Text; }
[StructLayout(LayoutKind.Sequential)]
struct Message { public Name What; public int Code; }
unsafe class Program {
    static int Main() {
        Marshal.FreeCoTaskMem(IntPtr.Zero);
        IntPtr empty = Marshal.AllocCoTaskMem(0);
        if (empty == IntPtr.Zero) return 1;
        Marshal.FreeCoTaskMem(empty);
        IntPtr p = Marshal.ReAllocCoTaskMem(IntPtr.Zero, 8);
        Marshal.WriteInt32(p, 0x12345678);
        p = Marshal.ReAllocCoTaskMem(p, 512);
        if (Marshal.ReadInt32(p) != 0x12345678) return 2;
        p = Marshal.ReAllocCoTaskMem(p, 0);
        if (p != IntPtr.Zero) return 3;
        p = Marshal.StringToCoTaskMemUni("Lumen\u20ac");
        if (Marshal.PtrToStringUni(p) != "Lumen\u20ac") return 4;
        Marshal.FreeCoTaskMem(p);

        IntPtr storage = Marshal.AllocHGlobal(Marshal.SizeOf<Message>());
        Message a = new Message { What = new Name { Text = "first" }, Code = 77 };
        Marshal.StructureToPtr(a, storage, false);
        GC.Collect();
        if (Marshal.PtrToStructure<Message>(storage).What.Text != "first") return 5;
        a.What.Text = "second";
        Marshal.StructureToPtr(a, storage, true);
        GC.Collect();
        Message b = Marshal.PtrToStructure<Message>(storage);
        Marshal.DestroyStructure<Message>(storage);
        Marshal.FreeHGlobal(storage);
        if (b.What.Text != "second" || b.Code != 77) return 6;
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    compare(&dll);
}

#[test]
fn managed_calli_and_layout_are_available_in_every_profile() {
    exercise("cil-portable-layout", r#"
using System;
using System.Runtime.InteropServices;
[StructLayout(LayoutKind.Sequential)]
struct Pair { public int X, Y; }
[StructLayout(LayoutKind.Sequential, Pack = 1)]
struct Message { public byte Tag; public bool Flag; public Pair Data; }
unsafe class Program {
    static int Sum(int a, int b) => a + b;
    static int Main() {
        delegate* managed<int, int, int> sum = &Sum;
        if (sizeof(Pair) != 8 || Marshal.SizeOf<Pair>() != 8 || Marshal.SizeOf<Message>() != 13) return 1;
        byte* bytes = stackalloc byte[16];
        var m = new Message { Tag = 7, Flag = true, Data = new Pair { X = 17, Y = 25 } };
        Marshal.StructureToPtr(m, (nint)bytes, false);
        if (bytes[0] != 7 || Marshal.ReadInt32((nint)bytes, 1) != 1) return 2;
        var back = Marshal.PtrToStructure<Message>((nint)bytes);
        if (back.Tag != 7 || !back.Flag || sum(back.Data.X, back.Data.Y) != 42) return 3;
        Marshal.DestroyStructure((nint)bytes, typeof(Message));
        return 0;
    }
}
"#);
}

#[cfg(not(feature = "interop"))]
#[test]
fn native_calls_fail_only_when_executed_and_try_load_clears_the_handle() {
    assert!(!lumen_cil::pinvoke::supported());
    exercise("cil-disabled-native", r#"
using System;
using System.Runtime.InteropServices;
unsafe class Program {
    [DllImport("lumen_disabled_library")]
    static extern int Import();
    [UnmanagedCallersOnly]
    static int Callback() => 5;
    static int MaybeCall(bool call) => call ? Import() : 42;
    static int Call(delegate* unmanaged<int> p) => p();
    static int Main() {
        if (MaybeCall(false) != 42) return 1;
        try { MaybeCall(true); return 2; } catch (PlatformNotSupportedException) { }
        nint handle = 123;
        if (NativeLibrary.TryLoad("lumen_disabled_library", out handle) || handle != 0) return 3;
        if (NativeLibrary.TryLoad("lumen_disabled_library", typeof(Program).Assembly, null, out handle) || handle != 0) return 4;
        try { NativeLibrary.Load("lumen_disabled_library"); return 5; } catch (PlatformNotSupportedException) { }
        try { delegate* unmanaged<int> ptr = &Callback; return ptr == null ? 6 : 7; }
        catch (PlatformNotSupportedException) { }
        // Disabled call sites must fail before interpreting the pointer value.
        try { Call(null); return 8; } catch (PlatformNotSupportedException) { }
        return 0;
    }
}
"#);
}

#[cfg(not(feature = "interop"))]
#[test]
fn non_null_callback_fails_before_replacing_a_marshaled_structure() {
    exercise("cil-disabled-callback", r#"
using System;
using System.Runtime.InteropServices;
delegate int Callback(int n);
struct Nested { public Callback Handler; }
struct Options { public int Id; public Nested Event; }
unsafe class Program {
    static int Twice(int n) => n + n;
    static int Main() {
        byte* bytes = stackalloc byte[Marshal.SizeOf<Options>()];
        nint ptr = (nint)bytes;
        var options = new Options { Id = 13 };
        Marshal.StructureToPtr(options, ptr, false);
        if (Marshal.ReadInt32(ptr) != 13) throw new Exception("Id was not written");
        if (Marshal.PtrToStructure<Options>(ptr).Event.Handler != null) return 1;
        options.Id = 14;
        options.Event.Handler = Twice;
        try { Marshal.StructureToPtr(options, ptr, true); return 2; }
        catch (PlatformNotSupportedException) { }
        if (Marshal.ReadInt32(ptr) != 13) throw new Exception($"Id changed to {Marshal.ReadInt32(ptr)}");
        try { Marshal.GetFunctionPointerForDelegate(options.Event.Handler); return 4; }
        catch (PlatformNotSupportedException) { }
        Marshal.DestroyStructure(ptr, typeof(Options));
        return options.Event.Handler(21) == 42 ? 0 : 5;
    }
}
"#);
}
