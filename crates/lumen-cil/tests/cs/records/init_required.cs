var c = new Cfg { Name = "a", Level = 3 };
Console.WriteLine(c.Name + c.Level + c.Opt);
var d = c with { Level = 4 };
Console.WriteLine(d.Level);
var t = new Tag("t") { Extra = 5 };
Console.WriteLine(t.Extra);
record Cfg { public required string Name { get; init; } public int Level { get; init; } public string Opt { get; init; } = "o"; }
class Tag(string n) { public string N = n; public int Extra { get; init; } }
record struct Dummy(int A);
