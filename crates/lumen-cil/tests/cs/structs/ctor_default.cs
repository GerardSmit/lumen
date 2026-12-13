var a = new S();
var b = default(S);
Console.WriteLine(a.X + " " + a.Name + " " + b.Y);
var c = new S2(5);
Console.WriteLine(c.X + " " + c.Y);
Console.WriteLine(new S2().Y);
S[] arr = new S[3];
Console.WriteLine(arr[2].X);
struct S { public int X; public string? Name; public double Y; }
struct S2 { public int X; public int Y = 7; public S2(int x) { X = x; } }
