// Native code calling back into managed code: the C library's qsort with a delegate comparer, a
// capturing lambda, an [UnmanagedCallersOnly] function pointer and an array of structs.
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

[UnmanagedFunctionPointer(CallingConvention.Cdecl)]
delegate int Compare(IntPtr a, IntPtr b);

[StructLayout(LayoutKind.Sequential)]
struct Item
{
    public int Key;
    public double Weight;
}

static unsafe class Native
{
    [DllImport("msvcrt", EntryPoint = "qsort", CallingConvention = CallingConvention.Cdecl)] static extern void WinSort(int[] items, nuint count, nuint size, Compare cmp);
    [DllImport("libc", EntryPoint = "qsort")] static extern void PosixSort(int[] items, nuint count, nuint size, Compare cmp);
    [DllImport("msvcrt", EntryPoint = "qsort", CallingConvention = CallingConvention.Cdecl)] static extern void WinSortItems(Item[] items, nuint count, nuint size, delegate* unmanaged<Item*, Item*, int> cmp);
    [DllImport("libc", EntryPoint = "qsort")] static extern void PosixSortItems(Item[] items, nuint count, nuint size, delegate* unmanaged<Item*, Item*, int> cmp);
    [DllImport("msvcrt", EntryPoint = "qsort", CallingConvention = CallingConvention.Cdecl)] static extern void WinSortRaw(int* items, nuint count, nuint size, IntPtr cmp);
    [DllImport("libc", EntryPoint = "qsort")] static extern void PosixSortRaw(int* items, nuint count, nuint size, IntPtr cmp);

    public static void Sort(int[] items, Compare cmp)
    {
        if (OperatingSystem.IsWindows()) WinSort(items, (nuint)items.Length, sizeof(int), cmp);
        else PosixSort(items, (nuint)items.Length, sizeof(int), cmp);
    }

    public static void SortItems(Item[] items, delegate* unmanaged<Item*, Item*, int> cmp)
    {
        if (OperatingSystem.IsWindows()) WinSortItems(items, (nuint)items.Length, (nuint)sizeof(Item), cmp);
        else PosixSortItems(items, (nuint)items.Length, (nuint)sizeof(Item), cmp);
    }

    public static void SortRaw(int* items, int count, IntPtr cmp)
    {
        if (OperatingSystem.IsWindows()) WinSortRaw(items, (nuint)count, sizeof(int), cmp);
        else PosixSortRaw(items, (nuint)count, sizeof(int), cmp);
    }
}

static unsafe class Program
{
    static int calls;

    static int Ascending(IntPtr a, IntPtr b)
    {
        calls++;
        return Marshal.ReadInt32(a).CompareTo(Marshal.ReadInt32(b));
    }

    [UnmanagedCallersOnly]
    static int ByWeight(Item* a, Item* b) => a->Weight.CompareTo(b->Weight);

    static void Main()
    {
        int[] numbers = { 5, 3, 9, 1, 7, 2, 8 };
        Native.Sort(numbers, Ascending);
        Console.WriteLine(string.Join(" ", numbers));
        Console.WriteLine("compared: " + (calls > 0));

        int seen = 0;
        Compare descending = (a, b) =>
        {
            seen++;
            return Marshal.ReadInt32(b) - Marshal.ReadInt32(a);
        };
        Native.Sort(numbers, descending);
        Console.WriteLine(string.Join(" ", numbers));
        Console.WriteLine("lambda saw calls: " + (seen > 0));
        Native.Sort(numbers, descending);
        Console.WriteLine("same delegate again: " + string.Join(" ", numbers));

        Item[] items = { new Item { Key = 1, Weight = 2.5 }, new Item { Key = 2, Weight = -1 }, new Item { Key = 3, Weight = 0.25 } };
        Native.SortItems(items, &ByWeight);
        foreach (var it in items) Console.WriteLine($"{it.Key}: {it.Weight}");

        int* raw = stackalloc int[4];
        raw[0] = 40; raw[1] = 10; raw[2] = 30; raw[3] = 20;
        Compare viaPointer = Ascending;
        IntPtr fp = Marshal.GetFunctionPointerForDelegate(viaPointer);
        Native.SortRaw(raw, 4, fp);
        Console.WriteLine($"{raw[0]} {raw[1]} {raw[2]} {raw[3]}");
        GC.KeepAlive(viaPointer);
        GC.KeepAlive(descending);
    }
}
