using System;
class T {
  static int Fib(int n) { return n < 2 ? n : Fib(n - 1) + Fib(n - 2); }
  static long FibL(long n) { return n < 2 ? n : FibL(n - 1) + FibL(n - 2); }
  static double FibD(double n) { return n < 2 ? n : FibD(n - 1) + FibD(n - 2); }
  static void Main() {
    Console.WriteLine(Fib(20));
    Console.WriteLine(FibL(22));
    Console.WriteLine(FibD(15));
  }
}
