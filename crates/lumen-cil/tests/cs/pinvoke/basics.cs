// P/Invoke into system libraries: integer, string, char and bool marshalling, CharSet entry
// point probing, SetLastError, and the exceptions for a missing library or entry point. Windows
// calls kernel32/user32, other systems the C library; both print the same lines.
using System;
using System.Runtime.InteropServices;

static class Win
{
    [DllImport("kernel32")] public static extern ulong GetTickCount64();
    [DllImport("kernel32")] public static extern uint GetCurrentProcessId();
    [DllImport("kernel32", CharSet = CharSet.Unicode)] public static extern int lstrlen(string s);
    [DllImport("kernel32.dll", EntryPoint = "lstrlenA", CharSet = CharSet.Ansi, ExactSpelling = true)] public static extern int LengthAnsi(string s);
    [DllImport("user32", CharSet = CharSet.Unicode)] public static extern bool IsCharAlphaW(char c);
    [DllImport("user32")] public static extern IntPtr CharUpperW(IntPtr c);
    [DllImport("kernel32", SetLastError = true)] public static extern void SetLastError(uint code);
    [DllImport("kernel32", EntryPoint = "LumenNoSuchFunction")] public static extern void Missing();
    [DllImport("msvcrt", CallingConvention = CallingConvention.Cdecl)] public static extern double strtod(string s, IntPtr end);
    [DllImport("msvcrt", CallingConvention = CallingConvention.Cdecl)] public static extern long _abs64(long x);
    [DllImport("msvcrt", EntryPoint = "abs", CallingConvention = CallingConvention.Cdecl)] public static extern short AbsAsShort(int x);
}

static class Posix
{
    [DllImport("libc")] public static extern long time(IntPtr t);
    [DllImport("libc")] public static extern int getpid();
    [DllImport("libc")] public static extern nuint strlen(string s);
    [DllImport("libc")] public static extern int isalpha(int c);
    [DllImport("libc")] public static extern int toupper(int c);
    [DllImport("libc", SetLastError = true)] public static extern int close(int fd);
    [DllImport("libc", EntryPoint = "LumenNoSuchFunction")] public static extern void Missing();
    [DllImport("libc")] public static extern double strtod(string s, IntPtr end);
    [DllImport("libc")] public static extern long llabs(long x);
    [DllImport("libc", EntryPoint = "abs")] public static extern short AbsAsShort(int x);
}

static class Nowhere
{
    [DllImport("lumen_no_such_library")] public static extern int Nothing();
}

static class Program
{
    static readonly bool IsWin = OperatingSystem.IsWindows();

    static void Main()
    {
        Console.WriteLine("clock positive: " + (IsWin ? Win.GetTickCount64() > 0 : Posix.time(IntPtr.Zero) > 0));
        Console.WriteLine("pid matches: " + ((IsWin ? (int)Win.GetCurrentProcessId() : Posix.getpid()) == Environment.ProcessId));
        Console.WriteLine("length: " + (IsWin ? Win.lstrlen("hello") : (int)Posix.strlen("hello")));
        Console.WriteLine("ansi length: " + (IsWin ? Win.LengthAnsi("abc") : (int)Posix.strlen("abc")));
        Console.WriteLine("empty length: " + (IsWin ? Win.lstrlen("") : (int)Posix.strlen("")));
        bool alphaA = IsWin ? Win.IsCharAlphaW('a') : Posix.isalpha('a') != 0;
        bool alpha1 = IsWin ? Win.IsCharAlphaW('1') : Posix.isalpha('1') != 0;
        Console.WriteLine($"alpha: {alphaA} {alpha1}");
        char upper = IsWin ? (char)(long)Win.CharUpperW((IntPtr)'q') : (char)Posix.toupper('q');
        Console.WriteLine("upper: " + upper);
        double d = IsWin ? Win.strtod("2.75", IntPtr.Zero) : Posix.strtod("2.75", IntPtr.Zero);
        Console.WriteLine("double: " + d);
        long big = IsWin ? Win._abs64(-1234567890123L) : Posix.llabs(-1234567890123L);
        Console.WriteLine("long: " + big);
        Console.WriteLine("short: " + (IsWin ? Win.AbsAsShort(-0x8001) : Posix.AbsAsShort(-0x8001)));

        bool set;
        if (IsWin)
        {
            Win.SetLastError(1234);
            set = Marshal.GetLastPInvokeError() == 1234;
        }
        else
        {
            Posix.close(-1);
            set = Marshal.GetLastPInvokeError() == 9;
        }
        Console.WriteLine("last error set: " + set);
        Console.WriteLine("win32 error same: " + (Marshal.GetLastWin32Error() == Marshal.GetLastPInvokeError()));

        try
        {
            if (IsWin) Win.Missing(); else Posix.Missing();
            Console.WriteLine("no exception");
        }
        catch (EntryPointNotFoundException e)
        {
            Console.WriteLine(e.GetType().Name);
        }
        try
        {
            Nowhere.Nothing();
            Console.WriteLine("no exception");
        }
        catch (DllNotFoundException e)
        {
            Console.WriteLine(e.GetType().Name);
        }
        try
        {
            Nowhere.Nothing();
        }
        catch (DllNotFoundException)
        {
            Console.WriteLine("still missing");
        }
    }
}
