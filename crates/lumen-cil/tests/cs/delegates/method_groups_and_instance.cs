var o = new Obj(10);
Func<int, int> f = o.Add;
Console.WriteLine(f(5));
o.Base = 100;
Console.WriteLine(f(5));
Func<int, int> g = Obj.Static;
Console.WriteLine(g(5));
Console.WriteLine(f.Target == o);
Console.WriteLine(g.Target == null);
Func<string> ts = o.ToString;
Console.WriteLine(ts());
Func<string> conv = 5.ToString;
Console.WriteLine(conv() == "5");
class Obj(int b) { public int Base = b; public int Add(int x) => Base + x; public static int Static(int x) => -x; public override string ToString() => "Obj" + Base; }
