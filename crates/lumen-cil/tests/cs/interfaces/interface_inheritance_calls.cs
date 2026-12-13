IDerived d = new Impl();
Console.WriteLine(d.A() + d.B());
IBase b = d;
Console.WriteLine(b.A());
Console.WriteLine(((IBase)new Impl()).A());
Console.WriteLine(Use(new Impl()));
static string Use<T>(T t) where T : IDerived => t.A() + t.B();
interface IBase { string A(); }
interface IDerived : IBase { string B(); }
class Impl : IDerived { public string A() => "a"; public string B() => "b"; }
