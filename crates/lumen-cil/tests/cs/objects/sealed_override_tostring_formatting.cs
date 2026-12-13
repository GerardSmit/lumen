object[] os = { new P(1), new Q(2), new R() };
foreach (var o in os) Console.WriteLine($"{o} | {o.ToString()} | {string.Format("{0}", o)} | {o is IFormattable}");
Console.WriteLine($"{new Q(7):x} {new Q(7):d3} {new Q(7),6}|{new Q(7),-6}|");
class P(int v) { public override string ToString() => "P" + v; }
class Q(int v) : IFormattable { public string ToString(string? f, IFormatProvider? p) => f switch { "x" => "Q" + v.ToString("x"), "d3" => "Q" + v.ToString("D3"), _ => "Q" + v }; public override string ToString() => ToString(null, null); }
class R : IFormattable { public string ToString(string? f, IFormatProvider? p) => "R!"; }
