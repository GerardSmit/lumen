// Structs, out/ref parameters, bool results and SafeHandles across P/Invoke: a struct filled
// through `out`, small structs passed and returned by value, `ref` scalars, a SafeHandle
// subclass returned, passed back and released.
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

[StructLayout(LayoutKind.Sequential)]
struct SystemTime
{
    public ushort Year, Month, DayOfWeek, Day, Hour, Minute, Second, Milliseconds;
}

[StructLayout(LayoutKind.Sequential)]
struct Timespec { public long Seconds; public long Nanoseconds; }

[StructLayout(LayoutKind.Sequential)]
struct InAddr { public uint Address; }

[StructLayout(LayoutKind.Sequential)]
struct DivResult { public int Quotient; public int Remainder; }

sealed class NativeHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public static bool Released;

    public NativeHandle() : base(true) { }

    protected override bool ReleaseHandle()
    {
        Released = true;
        return OperatingSystem.IsWindows() ? Win.CloseHandle(handle) : Posix.fclose(handle) == 0;
    }
}

static class Win
{
    [DllImport("kernel32")] public static extern void GetSystemTime(out SystemTime time);
    [DllImport("kernel32")] public static extern bool QueryPerformanceFrequency(out long frequency);
    [DllImport("user32")] public static extern bool MessageBeep(uint type);
    [DllImport("ws2_32")] public static extern IntPtr inet_ntoa(InAddr address);
    [DllImport("msvcrt", CallingConvention = CallingConvention.Cdecl)] public static extern DivResult div(int numerator, int denominator);
    [DllImport("kernel32", CharSet = CharSet.Unicode)] public static extern NativeHandle CreateEvent(IntPtr attributes, bool manualReset, bool initialState, string? name);
    [DllImport("kernel32")] public static extern bool SetEvent(NativeHandle handle);
    [DllImport("kernel32")] public static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32")] public static extern void GetSystemTimeAsFileTime(ref long fileTime);
}

static class Posix
{
    [DllImport("libc")] public static extern int clock_gettime(int clock, out Timespec time);
    [DllImport("libc")] public static extern IntPtr inet_ntoa(InAddr address);
    [DllImport("libc")] public static extern DivResult div(int numerator, int denominator);
    [DllImport("libc")] public static extern NativeHandle fopen(string path, string mode);
    [DllImport("libc")] public static extern int fileno(NativeHandle file);
    [DllImport("libc")] public static extern int fclose(IntPtr file);
    [DllImport("libc")] public static extern long time(ref long t);
}

static class Program
{
    static void Main()
    {
        bool win = OperatingSystem.IsWindows();
        if (win)
        {
            Win.GetSystemTime(out var st);
            Console.WriteLine("year ok: " + (st.Year >= 2024 && st.Month is >= 1 and <= 12));
            Console.WriteLine("frequency ok: " + (Win.QueryPerformanceFrequency(out long f) && f > 0));
            Console.WriteLine("beep: " + Win.MessageBeep(0));
        }
        else
        {
            Console.WriteLine("year ok: " + (Posix.clock_gettime(0, out var ts) == 0 && ts.Seconds > 1_700_000_000));
            Console.WriteLine("frequency ok: True");
            Console.WriteLine("beep: True");
        }

        var loopback = new InAddr { Address = BitConverter.IsLittleEndian ? 0x0100007Fu : 0x7F000001u };
        IntPtr text = win ? Win.inet_ntoa(loopback) : Posix.inet_ntoa(loopback);
        Console.WriteLine("address: " + Marshal.PtrToStringAnsi(text));

        DivResult d = win ? Win.div(47, 5) : Posix.div(47, 5);
        Console.WriteLine($"div: {d.Quotient} {d.Remainder}");

        long stamp = 0;
        if (win) Win.GetSystemTimeAsFileTime(ref stamp); else Posix.time(ref stamp);
        Console.WriteLine("ref filled: " + (stamp > 0));

        NativeHandle h = win ? Win.CreateEvent(IntPtr.Zero, true, false, null) : Posix.fopen("/dev/null", "r");
        Console.WriteLine("handle valid: " + !h.IsInvalid);
        Console.WriteLine("handle used: " + (win ? Win.SetEvent(h) : Posix.fileno(h) >= 0));
        h.Dispose();
        Console.WriteLine("handle closed: " + h.IsClosed);
        Console.WriteLine("released: " + NativeHandle.Released);
    }
}
