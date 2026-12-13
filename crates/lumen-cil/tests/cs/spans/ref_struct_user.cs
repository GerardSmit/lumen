var w = new Window(new[] { 1, 2, 3, 4, 5 });
Console.WriteLine(w.Sum(1, 3) + " " + w.Max());
Span<int> data = stackalloc int[] { 4, 7, 1 };
var w2 = new Window2(data);
Console.WriteLine(w2.Total());
ref struct Window2 { Span<int> d; public Window2(Span<int> d) { this.d = d; } public int Total() { int t = 0; foreach (var x in d) t += x; return t; } }
class Window(int[] a) { public int Sum(int start, int len) { var s = a.AsSpan(start, len); int t = 0; foreach (var x in s) t += x; return t; } public int Max() { var s = new ReadOnlySpan<int>(a); int m = int.MinValue; foreach (var x in s) if (x > m) m = x; return m; } }
