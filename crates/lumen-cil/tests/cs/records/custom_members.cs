var t = new Temp(21.5);
Console.WriteLine(t + " " + t.F + " " + t.Label);
Console.WriteLine(new Temp(21.5) == t);
var u = t with { C = 0 }; Console.WriteLine(u.F + " " + u);
var s = new Sealed(1); Console.WriteLine(s.ToString());
Console.WriteLine(new Pos(1, 2).Dist);
record Temp(double C) { public double F => C * 9 / 5 + 32; public string Label { get; init; } = "T"; }
record Sealed(int V) { public sealed override string ToString() => "S" + V; }
record Pos(int X, int Y) { public double Dist => Math.Sqrt(X * X + Y * Y); public Pos(int x) : this(x, x) { } }
