// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200,500 iters=5
using System;
using System.Collections.Generic;
namespace Prog;
static class P {
  static List<Func<long>> made = new List<Func<long>>();
  static (Func<long>, Func<bool>) Mk(long n) {
    long c = n;
    Func<long> inc = () => { c = (c * 3 + 1) % 1009; return c; };
    Func<bool> get = () => c > 0 && c < 2000;
    made.Add(inc);
    if (n == 0) return (inc, get);
    var r = Mk(n - 1);
    c += r.Item1();
    return (() => r.Item1() + inc(), () => r.Item2() && get());
  }
  static Func<long> CounterAt(long n) {
    if (n == 0) { long k = 0; return () => ++k; }
    var f = CounterAt(n - 1);
    f();
    return f;
  }
  public static void Main() {
    for (long i = 0; i < __ITERS__; i++) {
      made.Clear();
      var (f, ok) = Mk(__N__);
      long s = 0;
      for (int j = 0; j < 20; j++) s = (s + f()) % 1000003;
      long t = 0;
      foreach (var m in made) t = (t * 7 + m()) % 1000003;
      var c = CounterAt(__N__);
      if (i == 0 || i == __ITERS__ - 1) Console.WriteLine($"{s} {t} {ok()} {c()} {c()}");
    }
  }
}
