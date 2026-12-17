//! The explicit native loader holds independent references to each handle.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

#[cfg(windows)]
#[test]
fn operating_system_reads_the_native_version_and_platform() {
    let src = r#"
using System;
class Program {
    static int Main() {
        var os = Environment.OSVersion;
        Console.WriteLine(os.Version.Major);
        Console.WriteLine(os.Version.Minor);
        Console.WriteLine(os.Version.Build);
        return os.Platform == PlatformID.Win32NT && OperatingSystem.IsWindowsVersionAtLeast(os.Version.Major) ? 0 : 1;
    }
}
"#;
    let Some(dll) = dotnet::build("cil-native-version", src) else { return };
    let host = lumen_os::sysinfo::windows_version().unwrap();
    let expected = format!("{}\n{}\n{}", host.major, host.minor, host.build);
    for &mode in dotnet::ENTRY_MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
        assert_eq!(run.stdout.trim().replace("\r\n", "\n"), expected);
    }
}

#[test]
fn task_strings_survive_gc_and_replacement_on_both_sides_of_a_thunk() {
    if !lumen_cil::pinvoke::supported() {
        return;
    }
    let src = r#"
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
unsafe class Program {
    [UnmanagedFunctionPointer(CallingConvention.Cdecl, SetLastError = true, CharSet = CharSet.Unicode)]
    delegate string? Change([In, Out] ref string? text, int mode);

    [UnmanagedFunctionPointer(CallingConvention.Cdecl, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.LPUTF8Str)]
    delegate string? ConvertText(string? text);
    static string? Convert(string? text) { GC.Collect(); return text; }

    [StructLayout(LayoutKind.Sequential)]
    struct Message {
        [MarshalAs(UnmanagedType.LPWStr)] public string Name;
        public int Value;
    }
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    delegate int Update([In, Out] ref Message message);

    static string? Replace(ref string? text, int mode) {
        GC.Collect();
        string? original = text;
        text = mode == 0 ? new string('b', 8) : null;
        GC.Collect();
        return original;
    }

    static int Increment(ref Message message) {
        GC.Collect();
        int n = message.Name.Length;
        message.Name = new string('c', 5);
        message.Value += n;
        GC.Collect();
        return n;
    }

    [UnmanagedCallersOnly(CallConvs = new[] { typeof(CallConvCdecl) })]
    static nint Exchange(nint* slot, int mode) {
        string? text = Marshal.PtrToStringUni(*slot);
        Marshal.FreeCoTaskMem(*slot);
        *slot = mode == 0 ? Marshal.StringToCoTaskMemUni("changed") : 0;
        GC.Collect();
        return Marshal.StringToCoTaskMemUni(text);
    }

    static int Main() {
        Change change = Replace;
        var native = (delegate* unmanaged[Cdecl]<nint*, int, nint>)Marshal.GetFunctionPointerForDelegate(change);
        nint p = Marshal.StringToCoTaskMemUni("one");
        nint r = native(&p, 0);
        if (Marshal.PtrToStringUni(r) != "one" || Marshal.PtrToStringUni(p) != "bbbbbbbb") return 1;
        Marshal.FreeCoTaskMem(r);
        r = native(&p, 1);
        if (p != 0 || Marshal.PtrToStringUni(r) != "bbbbbbbb") return 2;
        Marshal.FreeCoTaskMem(r);
        if (native(&p, 1) != 0 || p != 0) return 3;
        GC.KeepAlive(change);

        ConvertText convert = Convert;
        var utf8 = (delegate* unmanaged[Cdecl]<nint, nint>)Marshal.GetFunctionPointerForDelegate(convert);
        nint utf16 = Marshal.StringToCoTaskMemUni("text\u20ac");
        nint converted = utf8(utf16);
        if (Marshal.PtrToStringUTF8(converted) != "text\u20ac") return 9;
        Marshal.FreeCoTaskMem(utf16);
        Marshal.FreeCoTaskMem(converted);
        GC.KeepAlive(convert);

        Update update = Increment;
        var entry = (delegate* unmanaged[Cdecl]<nint, int>)Marshal.GetFunctionPointerForDelegate(update);
        nint storage = Marshal.AllocHGlobal(Marshal.SizeOf<Message>());
        Marshal.StructureToPtr(new Message { Name = "first", Value = 37 }, storage, false);
        if (entry(storage) != 5) return 4;
        Message result = Marshal.PtrToStructure<Message>(storage);
        Marshal.DestroyStructure<Message>(storage);
        Marshal.FreeHGlobal(storage);
        if (result.Name != "ccccc" || result.Value != 42) return 5;
        GC.KeepAlive(update);

        var fn = (delegate* unmanaged[Cdecl]<nint*, int, nint>)&Exchange;
        var forward = Marshal.GetDelegateForFunctionPointer<Change>((nint)fn);
        string? s = "start";
        if (forward(ref s, 0) != "start" || s != "changed") return 6;
        if (forward(ref s, 1) != "changed" || s != null) return 7;
        if (forward(ref s, 1) != null || s != null) return 8;
        return 0;
    }
}
"#;
    let Some(dll) = dotnet::build("cil-native-strings", src) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::ENTRY_MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

/// Bind the OS functions by export address so these calls really cross
/// the native ABI, independently of CoreLib's internal-call registry.
#[cfg(any(windows, all(target_os = "linux", target_env = "gnu")))]
#[test]
fn task_memory_can_change_owners_across_native_calls() {
    if !lumen_cil::pinvoke::supported() {
        return;
    }
    let src = r#"
using System;
using System.Runtime.InteropServices;
unsafe class Program {
    static int Main() {
        bool windows = OperatingSystem.IsWindows();
        nint lib = NativeLibrary.Load(windows ? "ole32.dll" : "libc.so.6");
        var alloc = (delegate* unmanaged<nuint, nint>)NativeLibrary.GetExport(lib, windows ? "CoTaskMemAlloc" : "malloc");
        var resize = (delegate* unmanaged<nint, nuint, nint>)NativeLibrary.GetExport(lib, windows ? "CoTaskMemRealloc" : "realloc");
        var release = (delegate* unmanaged<nint, void>)NativeLibrary.GetExport(lib, windows ? "CoTaskMemFree" : "free");
        nint a = Marshal.AllocCoTaskMem(16);
        *(int*)a = 42;
        nint b = resize(a, 128);
        if (b == 0 || *(int*)b != 42) return 1;
        release(b);
        nint c = alloc(24);
        *(long*)c = 1234567890123L;
        nint d = Marshal.ReAllocCoTaskMem(c, 256);
        if (d == 0 || *(long*)d != 1234567890123L) return 2;
        Marshal.FreeCoTaskMem(d);
        NativeLibrary.Free(lib);
        return 0;
    }
}
"#;
    let Some(dll) = dotnet::build("cil-native-ownership", src) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::ENTRY_MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[test]
fn native_callback_copies_blittable_arrays_to_rooted_managed_storage() {
    if !lumen_cil::pinvoke::supported() {
        return;
    }
    let src = r#"
using System;
using System.Runtime.InteropServices;
struct Pair { public int Key, Value; }
class Program {
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    delegate int Compare([In, MarshalAs(UnmanagedType.LPArray, SizeConst=1)] Pair[] a,
                         [In, MarshalAs(UnmanagedType.LPArray, SizeConst=1)] Pair[] b);
    [DllImport("LIB", CallingConvention=CallingConvention.Cdecl)]
    static extern void qsort([In, Out] Pair[] entries, nuint count, nuint size, Compare comparer);
    static int CompareKeys(Pair[] a, Pair[] b) {
        GC.Collect();
        if (a.Length != 1 || b.Length != 1) throw new Exception();
        return a[0].Key - b[0].Key;
    }
    static int Main() {
        var items = new Pair[] { new Pair { Key = 3, Value = 9 }, new Pair { Key = 1, Value = 1 }, new Pair { Key = 2, Value = 4 } };
        qsort(items, 3, 8, CompareKeys);
        return items[0].Value == 1 && items[1].Value == 4 && items[2].Value == 9 ? 0 : 1;
    }
}
"#
    .replace("LIB", if cfg!(windows) { "ucrtbase.dll" } else { "libc" });
    let Some(dll) = dotnet::build("cil-native-arrays", &src) else { return };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn native_library_balances_loads_and_returns_callable_exports() {
    if !lumen_cil::pinvoke::supported() {
        return;
    }
    let (library, symbol) = if cfg!(windows) {
        ("kernel32.dll", "GetCurrentProcessId")
    } else if cfg!(target_vendor = "apple") {
        ("/usr/lib/libc.dylib", "getpid")
    } else if cfg!(target_os = "linux") && cfg!(target_env = "gnu") {
        ("libc.so.6", "getpid")
    } else {
        return;
    };
    let src = r#"
using System;
using System.Runtime.InteropServices;
class Program {
    static unsafe int Main() {
        const string lib = "LIBRARY", symbol = "SYMBOL";
        var caller = typeof(Program).Assembly;
        if (NativeLibrary.TryLoad("lumen_missing_library_5273", caller, null, out var missing) || missing != 0) return 1;
        var first = NativeLibrary.Load(lib, caller, null);
        if (!NativeLibrary.TryLoad(lib, out var other)) return 2;
        if (first != other || first == 0) return 3;
        NativeLibrary.Free(first);
        if (NativeLibrary.TryGetExport(other, "lumen_missing_export_5273", out var addr) || addr != 0) return 4;
        try { NativeLibrary.GetExport(other, "lumen_missing_export_5273"); return 5; }
        catch (EntryPointNotFoundException) { }
        addr = NativeLibrary.GetExport(other, symbol);
        if (((delegate* unmanaged<int>)addr)() != Environment.ProcessId) return 6;
        NativeLibrary.Free(other);
        return 0;
    }
}
"#
    .replace("LIBRARY", library)
    .replace("SYMBOL", symbol);
    let Some(dll) = dotnet::build("cil-native-library", &src) else { return };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}
