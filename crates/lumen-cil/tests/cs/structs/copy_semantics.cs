S a = new S { X = 1 };
S b = a;
b.X = 2;
Console.WriteLine(a.X + " " + b.X);
S[] arr = { a, b };
var c = arr[0]; c.X = 99;
Console.WriteLine(arr[0].X);
arr[0].X = 50;
Console.WriteLine(arr[0].X);
var l = new List<S> { a };
var e = l[0]; e.X = 7;
Console.WriteLine(l[0].X);
Mutate(a);
Console.WriteLine(a.X);
MutateRef(ref a);
Console.WriteLine(a.X);
void Mutate(S s) { s.X = 1000; }
void MutateRef(ref S s) { s.X = 1000; }
struct S { public int X; }
