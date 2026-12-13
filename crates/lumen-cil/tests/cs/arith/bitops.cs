using System;
class T {
  static void Main() {
    int a = 0x0F0F, b = 0x00FF;
    Console.WriteLine(a & b);
    Console.WriteLine(a | b);
    Console.WriteLine(a ^ b);
    Console.WriteLine(a << 4);
    Console.WriteLine(a >> 2);
    Console.WriteLine(-a >> 2);
    Console.WriteLine((uint)(-a) >> 2);
    Console.WriteLine(1 << 33);
    long c = 0x123456789ABCDEFL;
    Console.WriteLine(c >> 8);
    Console.WriteLine(c << 8);
    Console.WriteLine(-c >> 70);
    Console.WriteLine((ulong)c >> 4);
  }
}
