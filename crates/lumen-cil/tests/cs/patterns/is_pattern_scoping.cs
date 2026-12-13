object o = "text";
if (o is string s && s.Length > 2) Console.WriteLine(s.ToUpper());
if (!(o is int i)) Console.WriteLine("not int");
if (o is not string t) return; Console.WriteLine(t.Length);
bool Check(object x, out int val) { if (x is int v) { val = v; return true; } val = 0; return false; }
Console.WriteLine(Check(5, out var r1) + " " + r1 + " " + Check("x", out var r2) + " " + r2);
while (o is string str && str.Length > 0) { o = str[1..]; } Console.WriteLine(o is "" );
