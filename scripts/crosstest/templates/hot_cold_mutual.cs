// crosstest-stress: depths=1,8,50,95,96,97,98,100,120,128,200,500,1000 iters=5
using System;
namespace Prog;
static class P {
  static long g = 1;
  static bool Hot(long x) { return x > 0 && (x & 1) == 0 ? true : x > 10 && Hot2(x - 1); }
  static bool Hot2(long x) { return x % 3 == 0 || x % 5 == 0; }
  static long HotInt(long x, long y) { return y > 0 ? HotInt2(x + y) : x - 1; }
  static long HotInt2(long x) { return x % 97; }
  static bool IsEven(long n) { return n == 0 || IsOdd(n - 1); }
  static bool IsOdd(long n) { return n != 0 && IsEven(n - 1); }
  static long Cold(long n, long acc) {
    if (n == 0) {
      long s = 0;
      for (long i = 0; i < 50; i++) s += (Hot(i) ? 1 : 0) + HotInt(i, i & 3);
      return s + acc;
    }
    long r = Cold(n - 1, acc + (Hot(n) ? 1 : 0));
    g = (g * 31 + r) % 1000003;
    return r;
  }
  static long ColdTernary(long n) {
    if (n <= 0) return HotInt(n, 1);
    return n % 2 != 0 ? ColdTernary(n - 1) : HotInt(ColdTernary(n - 2), 1);
  }
  public static void Main() {
    for (long i = 0; i < 2000; i++) { Hot(i); HotInt(i, i & 1); }
    for (long i = 0; i < __ITERS__; i++) {
      var r = new object[] { Cold(__N__, 0), IsEven(__N__), IsOdd(__N__), IsEven(__N__ + 1), ColdTernary(__N__), g };
      if (i == 0 || i == __ITERS__ - 1) Console.WriteLine(string.Join(" ", r));
    }
  }
}
