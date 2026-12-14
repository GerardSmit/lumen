// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200 iters=10
using System;
using System.Collections.Generic;
using System.Linq;
namespace Prog;
static class P {
  static long calls = 0;
  static long Key(long x) { calls++; return (x * 7) % 11; }
  static long ViaSort(long n) {
    if (n == 0) return 1;
    long inner = 0;
    var a = new List<long> { 3, 1, 2 };
    a.Sort((x, y) => {
      if (inner == 0) inner = ViaSort(n - 1) + 1;
      int c = Key(x).CompareTo(Key(y));
      return c != 0 ? c : x.CompareTo(y);
    });
    return inner + a[0];
  }
  static long ViaConvert(long n) {
    if (n == 0) return 0;
    return new List<long> { n - 1 }.ConvertAll(new Converter<long, long>(ViaConvert))[0] + 1;
  }
  static long ViaLinq(long n) {
    if (n == 0) return 0;
    return new[] { n - 1 }.Select(ViaLinq).First() + 1;
  }
  static long ViaAggregate(long n) {
    if (n == 0) return 0;
    return new[] { 1L, 2L }.Aggregate(0L, (acc, v) => acc + (v == 1 ? ViaAggregate(n - 1) : 1));
  }
  static bool TailAnd(long x) { return x > 0 && Key(x) >= 0; }
  static long ViaFindAll(long n) {
    if (n == 0) return new List<long> { 1, 2, 3 }.FindAll(TailAnd).Count;
    return new List<long> { n }.FindAll(v => true).ConvertAll(v => ViaFindAll(v - 1))[0] + 1;
  }
  static long ViaDelegate(long n) {
    if (n == 0) return 0;
    Func<long, long> f = ViaDelegate;
    return f.Invoke(n - 1) + 1;
  }
  public static void Main() {
    for (long i = 0; i < __ITERS__; i++) {
      var r = new[] { ViaSort(__N__), ViaConvert(__N__), ViaLinq(__N__), ViaAggregate(__N__), ViaFindAll(__N__), ViaDelegate(__N__) };
      if (i == 0 || i == __ITERS__ - 1) Console.WriteLine(string.Join(" ", r));
    }
    Console.WriteLine(calls > 0);
  }
}
