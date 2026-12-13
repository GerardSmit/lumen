Func<int, int> f = x => x + 1;
var res = f.DynamicInvoke(4);
Console.WriteLine(res);
Delegate d = f;
Console.WriteLine(d.DynamicInvoke(9));
Console.WriteLine(f.Invoke(1));
Console.WriteLine(Delegate.Combine(null, f) == f);
Func<int, int> g = Delegate.CreateDelegate(typeof(Func<int, int>), typeof(Holder).GetMethod("Inc")!) as Func<int, int>;
Console.WriteLine(g(5));
class Holder { public static int Inc(int x) => x + 100; }
