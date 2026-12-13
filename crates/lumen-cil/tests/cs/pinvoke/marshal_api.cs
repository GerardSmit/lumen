// Marshal basics without native code: native sizes, StructureToPtr / PtrToStructure through
// unmanaged memory (bool as a 4-byte BOOL, ANSI chars, inline strings, packing, explicit
// layout, formatted classes) and the last-error slot.
using System;
using System.Runtime.InteropServices;

[StructLayout(LayoutKind.Sequential)]
struct Point3 { public int X; public double Y; public byte Z; }

[StructLayout(LayoutKind.Sequential, Pack = 1)]
struct Packed { public byte A; public int B; public short C; }

[StructLayout(LayoutKind.Sequential, Pack = 4)]
struct Pack4 { public byte A; public long B; }

[StructLayout(LayoutKind.Explicit, Size = 16)]
struct Overlay
{
    [FieldOffset(0)] public int I;
    [FieldOffset(0)] public float F;
    [FieldOffset(8)] public long L;
}

struct WithBool { public bool Flag; public int Value; }

struct WithByteBool { [MarshalAs(UnmanagedType.U1)] public bool Flag; public byte Tail; }

[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Ansi)]
struct WithChar { public char C; public short S; }

[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
struct WithName
{
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 8)] public string Name;
    public int Id;
}

struct Nested { public Point3 P; public WithBool B; }

unsafe struct Fixed { public fixed byte Data[10]; public int N; }

[StructLayout(LayoutKind.Sequential)]
class Header { public int A; public int B; }

static class Program
{
    static void Main()
    {
        Console.WriteLine("Point3 " + Marshal.SizeOf<Point3>());
        Console.WriteLine("Packed " + Marshal.SizeOf<Packed>());
        Console.WriteLine("Pack4 " + Marshal.SizeOf<Pack4>());
        Console.WriteLine("Overlay " + Marshal.SizeOf<Overlay>());
        Console.WriteLine("WithBool " + Marshal.SizeOf<WithBool>());
        Console.WriteLine("WithByteBool " + Marshal.SizeOf<WithByteBool>());
        Console.WriteLine("WithChar " + Marshal.SizeOf<WithChar>());
        Console.WriteLine("WithName " + Marshal.SizeOf<WithName>());
        Console.WriteLine("Nested " + Marshal.SizeOf<Nested>());
        Console.WriteLine("Fixed " + Marshal.SizeOf<Fixed>());
        Console.WriteLine("Header " + Marshal.SizeOf<Header>());
        Console.WriteLine("int " + Marshal.SizeOf<int>());
        Console.WriteLine("bool " + Marshal.SizeOf(typeof(bool)));
        Console.WriteLine("value " + Marshal.SizeOf(new Point3()));

        IntPtr p = Marshal.AllocHGlobal(64);
        Marshal.StructureToPtr(new Point3 { X = 7, Y = 2.5, Z = 9 }, p, false);
        Console.WriteLine($"raw {Marshal.ReadInt32(p)} {BitConverter.Int64BitsToDouble(Marshal.ReadInt64(p, 8))} {Marshal.ReadByte(p, 16)}");
        Marshal.WriteInt32(p, 0, 42);
        var point = Marshal.PtrToStructure<Point3>(p);
        Console.WriteLine($"point {point.X} {point.Y} {point.Z}");

        Marshal.StructureToPtr(new WithBool { Flag = true, Value = 5 }, p, false);
        Console.WriteLine($"bool as int {Marshal.ReadInt32(p)} {Marshal.ReadInt32(p, 4)}");
        Marshal.WriteInt32(p, 0, 0x100);
        Console.WriteLine("bool back " + Marshal.PtrToStructure<WithBool>(p).Flag);

        Marshal.StructureToPtr(new WithChar { C = 'Z', S = -2 }, p, false);
        Console.WriteLine($"char {Marshal.ReadByte(p)} {Marshal.ReadInt16(p, 2)}");
        Console.WriteLine("char back " + Marshal.PtrToStructure<WithChar>(p).C);

        Marshal.StructureToPtr(new WithName { Name = "abc", Id = 3 }, p, false);
        Console.WriteLine($"name {Marshal.ReadInt16(p)} {Marshal.ReadInt16(p, 6)} {Marshal.ReadInt32(p, 16)}");
        var named = Marshal.PtrToStructure<WithName>(p);
        Console.WriteLine($"name back {named.Name} {named.Id}");
        Marshal.StructureToPtr(new WithName { Name = "much too long", Id = 4 }, p, false);
        Console.WriteLine("truncated " + Marshal.PtrToStructure<WithName>(p).Name);

        Marshal.StructureToPtr(new Packed { A = 1, B = 0x01020304, C = 7 }, p, false);
        Console.WriteLine($"packed {Marshal.ReadInt32(p, 1)} {Marshal.ReadInt16(p, 5)}");

        Marshal.StructureToPtr(new Nested { P = new Point3 { X = 1, Y = 1.5, Z = 2 }, B = new WithBool { Flag = true, Value = 8 } }, p, false);
        Console.WriteLine($"nested {Marshal.ReadInt32(p, 24)} {Marshal.ReadInt32(p, 28)}");
        var nested = Marshal.PtrToStructure<Nested>(p);
        Console.WriteLine($"nested back {nested.P.Y} {nested.B.Flag} {nested.B.Value}");

        Marshal.WriteInt32(p, 0, 11);
        Marshal.WriteInt32(p, 4, 22);
        var header = new Header();
        Marshal.PtrToStructure(p, header);
        Console.WriteLine($"header {header.A} {header.B}");
        header.B = 33;
        Marshal.StructureToPtr(header, p, false);
        Console.WriteLine("header raw " + Marshal.ReadInt32(p, 4));

        Marshal.FreeHGlobal(p);

        Marshal.SetLastPInvokeError(77);
        Console.WriteLine($"last error {Marshal.GetLastPInvokeError()} {Marshal.GetLastWin32Error()}");
    }
}
