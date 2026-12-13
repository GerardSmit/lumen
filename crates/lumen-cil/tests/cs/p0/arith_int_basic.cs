using System;
class T {
  static int Add(int a, int b) { return a + b; }
  static void Main() {
    int a = 7, b = 3;
    Console.WriteLine(a + b);
    Console.WriteLine(a - b);
    Console.WriteLine(a * b);
    Console.WriteLine(a / b);
    Console.WriteLine(a % b);
    Console.WriteLine(-a);
    Console.WriteLine(~a);
    Console.WriteLine(-a / b);
    Console.WriteLine(-a % b);
    Console.WriteLine(Add(a, b) * 2);
  }
}
