var (a, b) = (1, 2); (a, b) = (b, a); Console.WriteLine(a + " " + b);
var (name, (x, y)) = ("p", (3, 4)); Console.WriteLine(name + x + y);
var d = new Dictionary<string, int> { ["k"] = 1 };
foreach (var (k, v) in d) Console.WriteLine(k + v);
var pt = new Pt(5, 6); var (px, py) = pt; Console.WriteLine(px * py);
(int q, int r) = Math.DivRem(17, 5); Console.WriteLine(q + " " + r);
int u, w; (u, w) = (7, 8); Console.WriteLine(u + w);
var arr = new[] { (1, "a"), (2, "b") }; foreach (var (n, s) in arr) Console.Write(n + s); Console.WriteLine();
var (_, second, _) = (1, 2, 3); Console.WriteLine(second);
Console.WriteLine(Ext(pt));
static string Ext(Pt p) { var (x, y) = p; return x + "," + y; }
class Pt(int x, int y) { public void Deconstruct(out int a, out int b) { a = x; b = y; } }
