var o = new Opt<int>(5);
Console.WriteLine(o.Or(0) + " " + default(Opt<int>).Or(-1));
var s = new Opt<string>("hi");
Console.WriteLine(s.Or("none") + " " + default(Opt<string>).Or("none"));
Console.WriteLine(o.Map(x => x * 2).Or(0));
readonly struct Opt<T>(T v) { readonly bool has = true; public T Or(T d) => has ? v : d;
  public Opt<U> Map<U>(Func<T, U> f) => has ? new Opt<U>(f(v)) : default; }
