Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<byte>());
Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<short>());
Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<int>());
Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<long>());
Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<double>());
Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<A>());
Console.WriteLine(System.Runtime.CompilerServices.Unsafe.SizeOf<B>());
unsafe { Console.WriteLine(sizeof(A) + " " + sizeof(B) + " " + sizeof(decimal) + " " + sizeof(char) + " " + sizeof(bool)); }
struct A { public int X; public int Y; }
struct B { public byte X; public long Y; public byte Z; }
