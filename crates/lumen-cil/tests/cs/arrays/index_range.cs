var a = new[] { 10, 20, 30, 40, 50 };
Console.WriteLine(a[^1] + " " + a[^2] + " " + a[0] + " " + a[a.Length - 1]);
Console.WriteLine(string.Join(",", a[1..3]) + " " + string.Join(",", a[..2]) + " " + string.Join(",", a[3..]) + " " + string.Join(",", a[^3..^1]) + " " + a[..].Length);
Index i = ^2; Range r = 1..^1;
Console.WriteLine(a[i] + " " + string.Join(",", a[r]) + " " + i.GetOffset(5) + " " + r.GetOffsetAndLength(5) + " " + i + " " + r);
var l = new List<int>(a); Console.WriteLine(l[^1] + " " + string.Join(",", l[1..3]));
Console.WriteLine("hello"[^1] + " " + "hello"[1..^1]);
try { _ = a[^6]; } catch (IndexOutOfRangeException) { Console.WriteLine("ioor"); }
try { _ = a[2..9]; } catch (ArgumentOutOfRangeException) { Console.WriteLine("oor"); }
