Console.WriteLine(Run(new W(), new W()));
Console.WriteLine(Pick<int>(new[] { 3, 7, 5 }, (a, b) => a > b));
Console.WriteLine(Pick<string>(new[] { "bb", "a", "ccc" }, (a, b) => a.Length > b.Length));
Console.WriteLine(Conv<int, double>(5, x => x / 2.0));
static string Run<A, B>(A a, B b) where A : IGreet where B : IGreet, new() => a.Hi() + b.Hi() + new B().Hi();
static T Pick<T>(T[] a, Func<T, T, bool> better) { var r = a[0]; foreach (var x in a) if (better(x, r)) r = x; return r; }
static U Conv<T, U>(T t, Func<T, U> f) => f(t);
interface IGreet { string Hi(); }
class W : IGreet { public string Hi() => "hi;"; }
