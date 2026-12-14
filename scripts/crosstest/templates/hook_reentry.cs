// crosstest-stress: depths=1,8,50,95,96,97,100,120,128 iters=10
using System;
using System.Collections.Generic;
using System.Linq;
namespace Prog;
class Key : IComparable<Key> {
  public long N;
  public Key(long n) { N = n; }
  public int CompareTo(Key? o) { P.Seen++; return P.Depth(N).CompareTo(P.Depth(o!.N)); }
  public static Key operator +(Key a, long b) => new Key(P.ViaOp(a.N - 1) + b);
}
abstract class Shape { public abstract long Depth(long n); }
class Square : Shape { public override long Depth(long n) => n == 0 ? 0 : new Circle().Depth(n - 1) + 1; }
class Circle : Shape { public override long Depth(long n) => n == 0 ? 0 : new Square().Depth(n - 1) + 1; }
interface IWalk { long Walk(long n); }
struct Walker : IWalk { public long Walk(long n) => n == 0 ? (P.Finite(n) ? 1 : 0) : ((IWalk)new Walker()).Walk(n - 1) + 1; }
static class P {
  public static long Seen = 0;
  public static bool Finite(long v) => v >= 0 && v < long.MaxValue;
  public static long Depth(long n) => n;
  public static long ViaOp(long n) => n <= 0 ? 0 : (new Key(n) + 1).N;
  static long ViaProp(long n) => n == 0 ? 0 : new Holder(n - 1).Value + 1;
  class Holder { long n; public Holder(long n) { this.n = n; } public long Value => ViaProp(n); }
  static IEnumerable<long> Iter(long n) {
    if (n == 0) { yield return 0; yield break; }
    foreach (long v in Iter(n - 1)) yield return v + 1;
  }
  static long ViaSort(long n) {
    if (n == 0) return 0;
    var a = new List<Key> { new Key(3), new Key(1), new Key(2) };
    a.Sort();
    return ViaSort(n - 1) + a[0].N;
  }
  public static void Main() {
    for (long i = 0; i < __ITERS__; i++) {
      var r = new long[] { ViaOp(__N__), ViaProp(__N__), Iter(__N__).First(), ViaSort(__N__), new Square().Depth(__N__), new Walker().Walk(__N__) };
      if (i == 0 || i == __ITERS__ - 1) Console.WriteLine(string.Join(" ", r) + " " + (Seen > 0));
    }
  }
}
