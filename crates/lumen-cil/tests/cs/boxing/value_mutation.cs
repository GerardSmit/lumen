var s = new S { V = 1 };
object o = s;
s.V = 2;
Console.WriteLine(((S)o).V + " " + s.V);
((S)o).V.ToString();
var l = new List<object> { s };
s.V = 3;
Console.WriteLine(((S)l[0]).V);
IMut m = s;
m.Set(9);
Console.WriteLine(s.V + " " + ((S)m).V);
object o2 = o;
((IMut)o2).Set(77);
Console.WriteLine(((S)o).V);
interface IMut { void Set(int v); }
struct S : IMut { public int V; public void Set(int v) => V = v; }
