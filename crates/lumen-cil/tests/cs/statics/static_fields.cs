using System;
class Counter {
  public static int Count;
  public static long Total = 100;
  public static double Ratio = 0.5;
  public static void Bump(int by) { Count += by; Total += Count; }
}
class T {
  static int calls;
  static int Next() { calls++; return calls; }
  static void Main() {
    Counter.Bump(2);
    Counter.Bump(3);
    Console.WriteLine(Counter.Count);
    Console.WriteLine(Counter.Total);
    Console.WriteLine(Counter.Ratio * 4);
    Console.WriteLine(Next() + Next() * 10);
    Console.WriteLine(calls);
  }
}
