using System;
class T {
  static void Main() {
    int a = 5, b = 9;
    Console.WriteLine(a < b);
    Console.WriteLine(a <= b);
    Console.WriteLine(a > b);
    Console.WriteLine(a >= b);
    Console.WriteLine(a == b);
    Console.WriteLine(a != b);
    uint u = 4000000000, v = 5;
    Console.WriteLine(u > v);
    Console.WriteLine(u < v);
    long l = -1;
    Console.WriteLine(l < 0);
    ulong ul = (ulong)l;
    Console.WriteLine(ul > 5);
    double n = double.NaN;
    Console.WriteLine(n == n);
    Console.WriteLine(n != n);
    Console.WriteLine(n < 1.0);
    Console.WriteLine(!(n >= 1.0));
    Console.WriteLine(1.5 < 2.5);
  }
}
