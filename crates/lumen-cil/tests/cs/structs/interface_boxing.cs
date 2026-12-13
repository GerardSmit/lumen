var s = new S(1);
IInc i = s;
i.Inc(); i.Inc();
Console.WriteLine(s.V + " " + ((S)i).V);
Gen(s);
Console.WriteLine(s.V);
static void Gen<T>(T t) where T : IInc { t.Inc(); Console.WriteLine(((S)(object)t).V); }
interface IInc { void Inc(); }
struct S(int v) : IInc { public int V = v; public void Inc() => V++; }
