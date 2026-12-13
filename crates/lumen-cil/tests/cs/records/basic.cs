var p = new Person("Ann", 30);
var q = new Person("Ann", 30);
Console.WriteLine(p + " " + (p == q) + " " + p.Equals(q) + " " + ReferenceEquals(p, q) + " " + (p.GetHashCode() == q.GetHashCode()));
var r = p with { Age = 31 };
Console.WriteLine(r + " " + p.Age + " " + (r != p));
var (n, a) = p; Console.WriteLine(n + a);
Console.WriteLine(p.Name + " " + new Person("Z", 1).CompareName(p));
var e = new Emp("Bob", 40, "eng"); Person pe = e;
Console.WriteLine(e + " " + (pe == new Person("Bob", 40)) + " " + pe.Equals(e) + " " + (e with { Dept = "ops" }));
Console.WriteLine(p.GetType().Name + " " + e.GetType().BaseType!.Name);
record Person(string Name, int Age) { public int CompareName(Person o) => string.CompareOrdinal(Name, o.Name); }
record Emp(string Name, int Age, string Dept) : Person(Name, Age);
