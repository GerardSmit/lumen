Func<int, int> inc = x => x + 1, dbl = x => x * 2;
Func<T, V> Compose<T, U, V>(Func<T, U> f, Func<U, V> g) => x => g(f(x));
Console.WriteLine(Compose(inc, dbl)(5) + " " + Compose(dbl, inc)(5) + " " + Compose(inc, (int x) => x.ToString() + "!")(1));
Func<int, Func<int, Func<int, int>>> add3 = a => b => c => a + b + c; Console.WriteLine(add3(1)(2)(3));
var memo = new Dictionary<int, long>(); Func<int, long> fib = null!; fib = n => n < 2 ? n : memo.TryGetValue(n, out var v) ? v : memo[n] = fib(n - 1) + fib(n - 2);
Console.WriteLine(fib(60) + " " + memo.Count);
Console.WriteLine(new[] { inc, dbl, inc }.Aggregate((f, g) => x => g(f(x)))(3));
Action<int>? chain = null; for (int i = 0; i < 3; i++) { int k = i; chain += x => Console.Write(x * k + " "); } chain!(10); Console.WriteLine();
