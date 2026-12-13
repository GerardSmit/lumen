var a = new S(1, "x"); var b = new S(1, "x");
Console.WriteLine(a.Equals(b));
Console.WriteLine(a.Equals((object)b));
Console.WriteLine(a.GetHashCode() == b.GetHashCode());
var c = new S2(1, 2); var d = new S2(1, 2);
Console.WriteLine(c.Equals(d) + " " + (c == d) + " " + (c != d));
Console.WriteLine(c);
struct S(int a, string b) { public int A = a; public string B = b; }
record struct S2(int A, int B);
