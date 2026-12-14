// crosstest-stress: depths=1,8,50,95,96,97,100,120,128 iters=10
using System;
using System.Collections.Generic;
using System.Linq;
namespace Prog;
class E : Exception { public long Code; public E(long c) { Code = c; } }
static class P {
  static long state = 0;
  static long Thrower(long n) { if (n == 0) throw new E(7); return n; }
  static long Unwrap(Exception x) { for (Exception? e = x; e != null; e = e.InnerException) if (e is E k) return k.Code; throw x; }
  static long BySort(long n) {
    if (n == 0) Thrower(0);
    var a = new List<long> { 2, 1 };
    long r = 0;
    a.Sort((x, y) => { if (r == 0) r = BySort(n - 1) + 1; return x.CompareTo(y); });
    return r;
  }
  static long ByConvert(long n) { return n == 0 ? Thrower(0) : new List<long> { n - 1 }.ConvertAll(new Converter<long, long>(ByConvert))[0] + 1; }
  static long ByLinq(long n) { return n == 0 ? Thrower(0) : new[] { n - 1 }.Select(ByLinq).Sum() + 1; }
  static long CatchAt(long n, long at) {
    if (n == at) {
      try { return ByConvert(n); } catch (E e) { state++; return -e.Code; }
    }
    return CatchAt(n + 1, at) + 1;
  }
  static long FinallyChain(long n) {
    if (n == 0) Thrower(0);
    try { return FinallyChain(n - 1); } finally { state += 2; }
  }
  static long Rethrow(long n) {
    if (n == 0) Thrower(0);
    try { return new List<long> { n - 1 }.ConvertAll(new Converter<long, long>(Rethrow))[0]; } catch (E e) { e.Code += 1; throw; }
  }
  static bool Ok(long x) { return x > 0 && Thrower(x) > 0; }
  public static void Main() {
    for (long i = 0; i < __ITERS__; i++) {
      var out_ = new List<string>();
      var fs = new (Func<long, long>, string)[] { (BySort, "s"), (ByConvert, "c"), (ByLinq, "l"), (FinallyChain, "f"), (Rethrow, "r") };
      foreach (var (f, tag) in fs) {
        try { out_.Add(f(__N__).ToString()); } catch (Exception e) { out_.Add(tag + Unwrap(e)); }
      }
      out_.Add(CatchAt(0, __N__ / 2).ToString());
      out_.Add(Ok(5).ToString());
      out_.Add(state.ToString());
      if (i == 0 || i == __ITERS__ - 1) Console.WriteLine(string.Join(" ", out_));
    }
  }
}
