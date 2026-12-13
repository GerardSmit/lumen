// Unmanaged function pointers: [UnmanagedCallersOnly] methods called through
// `delegate* unmanaged` (mixed integer and float arguments, pointers, a struct result), delegates
// turned into native function pointers and back, and a native C library function called through
// a pointer.
using System;
using System.Runtime.InteropServices;

struct Pair { public int A; public int B; }

delegate int BinOp(int a, int b);
delegate int Unary(int x);

static unsafe class Program
{
    [UnmanagedCallersOnly] static int Twice(int x) => x * 2;
    [UnmanagedCallersOnly] static double Mix(int a, double b, float c, long d) => a + b + c + d;
    [UnmanagedCallersOnly] static float Half(float x) => x / 2;
    [UnmanagedCallersOnly] static void Store(int* p, int v) { *p = v; }
    [UnmanagedCallersOnly] static Pair MakePair(int a, int b) => new Pair { A = a, B = b };
    [UnmanagedCallersOnly] static long Sum8(int a, int b, int c, int d, int e, int f, int g, long h) => a + b + c + d + e + f + g + h;

    [DllImport("kernel32", CharSet = CharSet.Ansi)] static extern IntPtr GetModuleHandleA(string name);
    [DllImport("kernel32", CharSet = CharSet.Ansi)] static extern IntPtr GetProcAddress(IntPtr module, string name);
    [DllImport("libc")] static extern IntPtr dlopen(string path, int mode);
    [DllImport("libc")] static extern IntPtr dlsym(IntPtr handle, string name);

    static IntPtr NativeFunction(string name) =>
        OperatingSystem.IsWindows() ? GetProcAddress(GetModuleHandleA("kernel32.dll"), name) : dlsym(dlopen(null, 2), name);

    static void Main()
    {
        delegate* unmanaged<int, int> twice = &Twice;
        Console.WriteLine(twice(21));
        delegate* unmanaged<int, double, float, long, double> mix = &Mix;
        Console.WriteLine(mix(1, 2.5, 0.5f, 10));
        delegate* unmanaged<float, float> half = &Half;
        Console.WriteLine(half(5f));
        int slot = 0;
        delegate* unmanaged<int*, int, void> store = &Store;
        store(&slot, 99);
        Console.WriteLine(slot);
        delegate* unmanaged<int, int, Pair> make = &MakePair;
        Pair pair = make(3, 4);
        Console.WriteLine($"{pair.A} {pair.B}");
        delegate* unmanaged<int, int, int, int, int, int, int, long, long> sum = &Sum8;
        Console.WriteLine(sum(1, 2, 3, 4, 5, 6, 7, 10_000_000_000));
        Console.WriteLine("same pointer: " + ((IntPtr)twice == (IntPtr)(delegate* unmanaged<int, int>)&Twice));

        BinOp add = (a, b) => a + b;
        IntPtr fp = Marshal.GetFunctionPointerForDelegate(add);
        Console.WriteLine("pointer: " + (fp != IntPtr.Zero));
        Console.WriteLine("stable: " + (fp == Marshal.GetFunctionPointerForDelegate(add)));
        var call = (delegate* unmanaged<int, int, int>)fp;
        Console.WriteLine(call(2, 3));
        BinOp back = Marshal.GetDelegateForFunctionPointer<BinOp>(fp);
        Console.WriteLine(back(10, 20));

        Unary viaNative = Marshal.GetDelegateForFunctionPointer<Unary>((IntPtr)twice);
        Console.WriteLine(viaNative(8));
        Console.WriteLine("round trip: " + (Marshal.GetFunctionPointerForDelegate(viaNative) == (IntPtr)twice));

        if (OperatingSystem.IsWindows())
        {
            var mulDiv = (delegate* unmanaged<int, int, int, int>)NativeFunction("MulDiv");
            Console.WriteLine("native: " + mulDiv(-6, 7, 1));
        }
        else
        {
            var labs = (delegate* unmanaged<nint, nint>)NativeFunction("labs");
            Console.WriteLine("native: " + -labs(-42));
        }
        GC.KeepAlive(add);
    }
}
