static void Out(out int a, out string b) { a = 1; b = "x"; }
Out(out int p, out var q); Console.WriteLine(p + q);
Out(out _, out _);
static void Inc(ref int x) => x++;
int v = 1; Inc(ref v); Inc(ref v); Console.WriteLine(v);
int[] arr = { 1 }; Inc(ref arr[0]); Console.WriteLine(arr[0]);
static int In(in int x) => x * 2; Console.WriteLine(In(v) + In(5) + In(in v));
Console.WriteLine(int.TryParse("5", out var n) ? n : -1);
static (int, int) DivRem(int a, int b, out int rem) { rem = a % b; return (a / b, rem); } var (qq, rr) = DivRem(17, 5, out var r2); Console.WriteLine(qq + " " + rr + " " + r2);
static void Params(params int[] xs) => Console.WriteLine(xs.Length);
Params(); Params(1); Params(1, 2, 3); Params(new[] { 1, 2 });
static void Named(int a, int b = 2, int c = 3) => Console.WriteLine($"{a}{b}{c}");
Named(1); Named(1, c: 9); Named(c: 1, a: 5);
