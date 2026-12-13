Console.WriteLine("hello".Shout());
Console.WriteLine(5.Double() + " " + 5.Pow(3));
Console.WriteLine(new[] { 1, 2, 3 }.Total());
Console.WriteLine(new List<string> { "a", "b" }.JoinWith("-"));
Console.WriteLine(Ext.Shout("x"));
string? n = null;
Console.WriteLine(n.OrEmpty().Length);
Console.WriteLine(new P(3).Next().Next().V);
static class Ext {
  public static string Shout(this string s) => s.ToUpper() + "!";
  public static int Double(this int x) => x * 2;
  public static int Pow(this int x, int p) { int r = 1; for (int i = 0; i < p; i++) r *= x; return r; }
  public static int Total(this IEnumerable<int> e) { int s = 0; foreach (var x in e) s += x; return s; }
  public static string JoinWith<T>(this IEnumerable<T> e, string sep) => string.Join(sep, e);
  public static string OrEmpty(this string? s) => s ?? "";
  public static P Next(this P p) => new(p.V + 1);
}
record P(int V);
