using System;
class Bad {
  public static int V = Init();
  static int Init() { T.Count++; return 1 / T.Zero(); }
}
class Good {
  public static int V = 7;
}
class T {
  public static int Count;
  public static int Zero() { return 0; }
  static int Read() {
    try { return Bad.V; }
    catch (TypeInitializationException) { return -1; }
  }
  static void Main() {
    Console.WriteLine(Read());
    Console.WriteLine(Read());
    Console.WriteLine(Count);
    Console.WriteLine(Good.V);
    try { Console.WriteLine(Bad.V); } catch (DivideByZeroException) { Console.WriteLine(100); } catch (TypeInitializationException) { Console.WriteLine(101); }
  }
}
