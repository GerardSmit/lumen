var a = new P(1, 2); var b = new P(1, 2);
Console.WriteLine(a + " " + (a == b) + " " + a.Equals(b) + " " + (a with { X = 5 }));
var m = new M { X = 1 }; m.X = 2; Console.WriteLine(m);
var ro = new R(3); Console.WriteLine(ro + " " + ro.V);
var (x, y) = a; Console.WriteLine(x + y);
var d = new Dictionary<P, string> { [a] = "found" }; Console.WriteLine(d[b]);
Console.WriteLine(a.GetHashCode() == b.GetHashCode());
record struct P(int X, int Y);
record struct M { public int X { get; set; } }
readonly record struct R(int V);
