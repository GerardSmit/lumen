using System;
class Util {
  public static int Twice(int x) { return x * 2; }
  public static long Mix(int a, long b, double c, float d, byte e, char f) { return a + b + (long)c + (long)d + e + f; }
  public static void Print(int x) { Console.WriteLine(x); }
  public static double Half(double x) { return x / 2; }
  public static int Many(int a, int b, int c, int d, int e, int f, int g, int h) { return a + 2*b + 3*c + 4*d + 5*e + 6*f + 7*g + 8*h; }
}
class T {
  static void Swap(ref int a, ref int b) { int t = a; a = b; b = t; }
  static void Main() {
    Console.WriteLine(Util.Twice(21));
    Console.WriteLine(Util.Mix(1, 2L, 3.9, 4.9f, 5, 'a'));
    Util.Print(Util.Twice(Util.Twice(5)));
    Console.WriteLine(Util.Half(5));
    Console.WriteLine(Util.Many(1, 2, 3, 4, 5, 6, 7, 8));
  }
}
