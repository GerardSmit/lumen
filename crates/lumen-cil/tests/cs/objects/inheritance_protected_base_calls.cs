var d = new Leaf(); d.Run();
Console.WriteLine(d.Total);
IPrint p = d; p.Print();
abstract class Root { protected int Count; protected abstract string Name { get; } public virtual void Run() { Count++; Console.WriteLine("Root.Run " + Name); } public int Total => Count; }
class Mid : Root { protected override string Name => "mid"; public override void Run() { base.Run(); Count += 10; Console.WriteLine("Mid.Run"); } }
class Leaf : Mid, IPrint { protected override string Name => "leaf+" + base.Name; public override void Run() { Console.WriteLine("Leaf.Run"); base.Run(); } public void Print() => Console.WriteLine("print " + Name + Count); }
interface IPrint { void Print(); }
