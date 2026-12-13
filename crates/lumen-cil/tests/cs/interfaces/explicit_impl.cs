var c = new C();
Console.WriteLine(c.Run());
Console.WriteLine(((IA)c).Run());
Console.WriteLine(((IB)c).Run());
IA a = c; IB b = c;
Console.WriteLine(a.Run() + b.Run());
interface IA { string Run(); } interface IB { string Run(); }
class C : IA, IB { public string Run() => "C"; string IA.Run() => "A"; string IB.Run() => "B"; }
