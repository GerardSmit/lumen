using System;
class T {
  static void Main() {
    long m = long.MaxValue;
    long n = long.MinValue;
    Console.WriteLine(m + 1);
    Console.WriteLine(n - 1);
    Console.WriteLine(m * 3);
    Console.WriteLine(m / 7);
    Console.WriteLine(n % 1000);
    Console.WriteLine(1L << 40);
    ulong u = ulong.MaxValue;
    Console.WriteLine(u);
    Console.WriteLine(u / 3);
    Console.WriteLine(u % 10);
    Console.WriteLine(u + 2);
  }
}
