using System;
class T {
  static void Log(int x) { Console.WriteLine(x); }
  static int One() {
    try { try { return 1; } finally { Log(1); } }
    finally { Log(2); }
  }
  static int Loop() {
    int sum = 0;
    for (int i = 0; i < 5; i++) {
      try {
        if (i == 1) continue;
        if (i == 3) break;
        sum += i;
      } finally { Log(10 + i); }
    }
    return sum;
  }
  static void Deep(int n, int z) {
    try {
      if (n == 0) Log(100 / z);
      else Deep(n - 1, z);
    } finally { Log(200 + n); }
  }
  static int Catches() {
    try {
      try { Deep(2, 0); }
      finally { Log(300); }
    } catch (DivideByZeroException) {
      Log(301);
      return 7;
    }
    return 0;
  }
  static int Nested() {
    int r = 0;
    try {
      try { r += 1; throw null; }
      catch (DivideByZeroException) { r += 100; }
      finally { r += 10; Log(400); }
    } catch (NullReferenceException) { r += 1000; }
    finally { Log(401); }
    return r;
  }
  static void Main() {
    Console.WriteLine(One());
    Console.WriteLine(Loop());
    Console.WriteLine(Catches());
    Console.WriteLine(Nested());
  }
}
