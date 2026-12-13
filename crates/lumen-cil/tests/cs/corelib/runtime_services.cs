using System;
class T {
  static void Main() {
    Console.WriteLine(GC.MaxGeneration);
    GC.Collect();
    GC.KeepAlive("x");
    Console.WriteLine(Environment.ProcessorCount > 0);
    Console.WriteLine(Environment.ProcessorCount == Environment.ProcessorCount);
  }
}