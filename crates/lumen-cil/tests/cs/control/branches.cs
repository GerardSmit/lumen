using System;
class T {
  static int Sign(int x) { if (x < 0) return -1; if (x > 0) return 1; return 0; }
  static string Name(int x) { switch (x) { case 0: return "zero"; case 1: return "one"; case 2: return "two"; case 5: return "five"; default: return "many"; } }
  static int Tern(bool b, int x, int y) { return b ? x : y; }
  static void Main() {
    Console.WriteLine(Sign(-5));
    Console.WriteLine(Sign(0));
    Console.WriteLine(Sign(9));
    for (int i = 0; i < 7; i++) Console.WriteLine(Name(i));
    Console.WriteLine(Tern(true, 1, 2));
    Console.WriteLine(Tern(false, 1, 2));
    bool p = true, q = false;
    Console.WriteLine(p && q);
    Console.WriteLine(p || q);
    Console.WriteLine(!p);
  }
}
