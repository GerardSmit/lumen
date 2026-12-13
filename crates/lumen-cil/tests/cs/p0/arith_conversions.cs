using System;
class T {
  static void Main() {
    int a = 300;
    Console.WriteLine(unchecked((byte)a));
    Console.WriteLine(unchecked((sbyte)a));
    Console.WriteLine(unchecked((short)70000));
    Console.WriteLine(unchecked((ushort)70000));
    Console.WriteLine((long)a);
    Console.WriteLine(unchecked((ulong)-1));
    Console.WriteLine(unchecked((uint)-1));
    double d = 3.99;
    Console.WriteLine((int)d);
    Console.WriteLine((int)-d);
    Console.WriteLine((long)1e10);
    Console.WriteLine((float)d);
    Console.WriteLine((double)(float)0.1);
    Console.WriteLine((double)a);
    uint u = 4000000000;
    Console.WriteLine((long)u);
    Console.WriteLine((double)u);
    Console.WriteLine((char)65);
    Console.WriteLine((int)'z');
    Console.WriteLine((byte)255 + 1);
  }
}
