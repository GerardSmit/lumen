static IEnumerable<int> Evens(int max) { for (int i = 0; i <= max; i += 2) yield return i; }
static IEnumerable<T> Where2<T>(IEnumerable<T> s, Func<T, bool> p) { foreach (var x in s) if (p(x)) yield return x; }
static IEnumerable<int> Fib() { int a = 0, b = 1; while (true) { yield return a; (a, b) = (b, a + b); } }
Console.WriteLine(string.Join(",", Evens(10)));
Console.WriteLine(string.Join(",", Where2(Evens(20), x => x % 3 == 0)));
Console.WriteLine(string.Join(",", Fib().Take(12)));
Console.WriteLine(Fib().SkipWhile(x => x < 100).First());
Console.WriteLine(Fib().Where(x => x % 2 == 0).Take(5).Sum());
