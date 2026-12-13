Op add = (a, b) => a + b;
Op mul = (a, b) => a * b;
Console.WriteLine(add(3, 4) + " " + mul(3, 4));
Console.WriteLine(Fold(new[] { 1, 2, 3, 4 }, add, 0) + " " + Fold(new[] { 1, 2, 3, 4 }, mul, 1));
Gen<string> g = s => s + s;
Console.WriteLine(g("ab"));
RefOp r = (ref int x) => x *= 3;
int v = 4; r(ref v); Console.WriteLine(v);
OutOp o = (out int x) => { x = 9; return true; };
Console.WriteLine(o(out int w) + " " + w);
Console.WriteLine(add.GetType().Name);
static int Fold(int[] a, Op f, int init) { foreach (var x in a) init = f(init, x); return init; }
delegate int Op(int a, int b);
delegate T Gen<T>(T t);
delegate void RefOp(ref int x);
delegate bool OutOp(out int x);
