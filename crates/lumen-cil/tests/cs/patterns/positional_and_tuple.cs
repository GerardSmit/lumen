static string F(int a, int b) => (a, b) switch { (0, 0) => "00", (0, _) => "0x", (_, 0) => "x0", (var x, var y) when x == y => "eq", (> 0, > 0) => "pp", _ => "other" };
Console.WriteLine(F(0, 0) + F(0, 5) + F(5, 0) + F(3, 3) + F(1, 2) + F(-1, 2));
static string G((int, string) t) => t switch { (1, "a") => "1a", (_, "b") => "xb", (var n, _) => "n" + n };
Console.WriteLine(G((1, "a")) + G((9, "b")) + G((7, "c")));
var p = new P(1, 2, 3); var (x, y, z) = p; Console.WriteLine(x + y + z);
Console.WriteLine(p is (1, _, 3) ? "yes" : "no");
Console.WriteLine(p is (var a, > 1, var c) && a + c == 4);
static string Traffic(string s, bool emerg) => (s, emerg) switch { (_, true) => "stop", ("red", _) => "stop", ("green", _) => "go", _ => "wait" };
Console.WriteLine(Traffic("green", false) + Traffic("green", true) + Traffic("x", false));
class P(int a, int b, int c) { public void Deconstruct(out int x, out int y, out int z) { x = a; y = b; z = c; } }
