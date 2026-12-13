var p = new P { Name = "a", Age = 3, Addr = { City = "x" }, Tags = { "t1", "t2" } };
Console.WriteLine(p.Name + p.Age + p.Addr.City + p.Tags.Count);
var q = new P(5) { Name = "q" }; Console.WriteLine(q.Age + q.Name);
var r = new P().Self().Self(); Console.WriteLine(r.Name == null);
Console.WriteLine(new P { Age = 1 }.Chain(x => x.Age++).Age);
class Addr { public string City = ""; }
class P { public string? Name; public int Age; public Addr Addr = new(); public List<string> Tags = new();
  public P() { } public P(int age) : this() { Age = age; }
  public P Self() => this; public P Chain(Action<P> a) { a(this); return this; } }
