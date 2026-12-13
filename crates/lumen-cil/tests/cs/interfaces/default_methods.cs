IGreeter g = new Plain();
Console.WriteLine(g.Greet());
Console.WriteLine(g.Shout());
IGreeter h = new Custom();
Console.WriteLine(h.Greet() + " " + h.Shout());
Console.WriteLine(new Custom().Greet());
Console.WriteLine(IGreeter.Static());
interface IGreeter { string Name { get; } string Greet() => "Hello " + Name; string Shout() => Greet().ToUpper() + "!"; static string Static() => "static"; }
class Plain : IGreeter { public string Name => "world"; }
class Custom : IGreeter { public string Name => "c"; public string Greet() => "Yo " + Name; }
