Console.WriteLine(Id(5) + Id("s") + Id(2.5));
Console.WriteLine(string.Join(",", Map(new[] { 1, 2, 3 }, x => x * x)));
Console.WriteLine(string.Join(",", Map(new[] { "a", "bb" }, x => x.Length)));
int x = 1, y = 2; Swap(ref x, ref y); Console.WriteLine(x + " " + y);
string p = "p", q = "q"; Swap(ref p, ref q); Console.WriteLine(p + q);
Console.WriteLine(typeof(Holder<>).Name + " " + Holder<int>.Name() + " " + Holder<string>.Name());
static T Id<T>(T t) => t;
static U[] Map<T, U>(T[] a, Func<T, U> f) { var r = new U[a.Length]; for (int i = 0; i < a.Length; i++) r[i] = f(a[i]); return r; }
static void Swap<T>(ref T a, ref T b) { (a, b) = (b, a); }
static class Holder<T> { public static string Name() => typeof(T).Name; }
