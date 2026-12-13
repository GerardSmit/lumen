using System;
class T {
  static int Sum(int n) { return n == 0 ? 0 : n + Sum(n - 1); }
  static long Fact(int n) { return n <= 1 ? 1 : n * Fact(n - 1); }
  static int Gcd(int a, int b) { return b == 0 ? a : Gcd(b, a % b); }
  static bool IsEven(int n) { return n == 0 ? true : IsOdd(n - 1); }
  static bool IsOdd(int n) { return n == 0 ? false : IsEven(n - 1); }
  static int Ack(int m, int n) { return m == 0 ? n + 1 : (n == 0 ? Ack(m - 1, 1) : Ack(m - 1, Ack(m, n - 1))); }
  static void Main() {
    Console.WriteLine(Sum(5000));
    Console.WriteLine(Fact(20));
    Console.WriteLine(Gcd(1071, 462));
    Console.WriteLine(IsEven(100));
    Console.WriteLine(IsOdd(7));
    Console.WriteLine(Ack(2, 3));
  }
}
