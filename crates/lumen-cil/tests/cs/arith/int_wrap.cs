using System;
class T {
  static void Main() {
    int m = int.MaxValue;
    int n = int.MinValue;
    Console.WriteLine(m + 1);
    Console.WriteLine(n - 1);
    Console.WriteLine(m * 2);
    Console.WriteLine(m * m);
    Console.WriteLine(-n);
    Console.WriteLine(unchecked(m + m));
    uint u = uint.MaxValue;
    Console.WriteLine(u + 1);
    Console.WriteLine(u * 2);
    Console.WriteLine(u);
  }
}
