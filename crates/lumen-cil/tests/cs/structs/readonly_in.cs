var p = new P(3, 4);
Console.WriteLine(Len(in p));
Console.WriteLine(p.Dist());
ref readonly var q = ref p;
Console.WriteLine(q.X);
static double Len(in P p) => Math.Sqrt(p.X * p.X + p.Y * p.Y);
readonly struct P(double x, double y) { public double X { get; } = x; public double Y { get; } = y; public double Dist() => Math.Sqrt(X * X + Y * Y); }
