var a = new { X = 1, Y = "s" }; var b = new { X = 1, Y = "s" }; var c = new { Y = "s", X = 1 };
Console.WriteLine(a + " " + a.Equals(b) + " " + (a == b) + " " + a.GetType().Equals(b.GetType()) + " " + a.GetType().Equals(c.GetType()));
var l = new[] { new { N = "x", V = 2 }, new { N = "y", V = 1 } };
Console.WriteLine(string.Join(",", l.OrderBy(i => i.V).Select(i => i.N)));
var n = new { a.X, Z = 3 }; Console.WriteLine(n);
var with = a with { X = 5 }; Console.WriteLine(with);
Console.WriteLine(a.GetHashCode() == b.GetHashCode());
