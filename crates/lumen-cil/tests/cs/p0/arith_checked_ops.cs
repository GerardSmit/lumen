using System;
class T {
  static void Main() {
    int a = 1000, b = 2000;
    Console.WriteLine(checked(a + b));
    Console.WriteLine(checked(a * b));
    Console.WriteLine(checked(b - a));
    long c = 5000000000L;
    Console.WriteLine(checked(c + 1));
    uint u = 10;
    Console.WriteLine(checked(u + 5));
    Console.WriteLine(checked((byte)200));
  }
}
