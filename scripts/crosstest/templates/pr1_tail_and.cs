// crosstest-stress: depths=1,8,50,95,96,97,98,100,119,120,121,128,200,500,1000 iters=20
using System;
namespace Prog;
static class P {
  static long hits = 0;
  static long total = 0;
  static bool Finite(double v) { return double.IsFinite(v) && float.IsFinite((float)v); }
  static bool Both(long a, double b) { hits++; return a > 0 && Finite(b); }
  static bool Pick(long a) { return a > 2 ? Both(a, a) : Finite(a); }
  static bool Either(long a) { return a < 0 || Finite(a); }
  static long Sum3(long a, long b, long c) { return a + b + c; }
  static long B(bool b) { return b ? 1 : 0; }
  static string Deep(long n) {
    if (n == 0) return $"{B(Finite(2))}{B(Finite(double.NaN))}{B(Finite(1e300))}{B(Both(1, 2))}{B(Pick(3))}{B(Either(-1))}";
    string r = Deep(n - 1);
    total = Sum3(total, 1, 0);
    return r;
  }
  static bool DeepTail(long n, long acc) {
    if (n == 0) return acc > 0 && Finite(acc);
    return DeepTail(n - 1, acc + 1);
  }
  static bool DeepLambda(long n) {
    Func<long, bool> f = x => x > 0 && Finite(x);
    if (n == 0) return f(1);
    bool r = DeepLambda(n - 1);
    return r && f(n);
  }
  static long DeepMixed(long n) {
    if (n == 0) return Pick(5) ? 1 : 0;
    long a = DeepMixed(n - 1);
    long b = Both(n, a) ? 2 : 3;
    return a + b;
  }
  public static void Main() {
    for (long i = 0; i < __ITERS__; i++) {
      string s = Deep(__N__);
      long t = B(DeepTail(__N__, i));
      long u = B(DeepLambda(__N__));
      long m = DeepMixed(__N__);
      long k = Sum3(i, 2, 3);
      if (i == 0 || i == __ITERS__ - 1) Console.WriteLine($"{i} {s} {t} {u} {m} {k}");
    }
    Console.WriteLine($"{hits} {total}");
  }
}
