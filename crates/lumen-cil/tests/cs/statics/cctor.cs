using System;
class A {
  public static readonly int X = Init("A.X", 10);
  public static int Y = X + 5;
  static int Init(string name, int v) { Console.WriteLine(name); return v; }
  static A() { Console.WriteLine("A cctor"); }
  public static int Get() { return X + Y; }
}
class B {
  public static int V = 7;
}
class T {
  static void Main() {
    Console.WriteLine("start");
    Console.WriteLine(B.V);
    Console.WriteLine(A.Get());
    Console.WriteLine(A.Y);
  }
}
