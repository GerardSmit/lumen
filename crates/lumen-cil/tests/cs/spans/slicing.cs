int[] a = { 0, 1, 2, 3, 4, 5, 6, 7 };
Span<int> s = a;
var mid = s.Slice(2, 4);
mid[0] = 99;
Console.WriteLine(string.Join(",", a));
Console.WriteLine(string.Join(",", s[..3].ToArray()) + " " + string.Join(",", s[^2..].ToArray()) + " " + s[3..5].Length);
var rs = new ReadOnlySpan<int>(a, 1, 3);
Console.WriteLine(rs.Length + " " + rs[0]);
try { _ = s.Slice(5, 10); } catch (ArgumentOutOfRangeException) { Console.WriteLine("oor"); }
try { _ = s[8]; } catch (IndexOutOfRangeException) { Console.WriteLine("ioor"); }
Console.WriteLine(s.IsEmpty + " " + Span<int>.Empty.IsEmpty + " " + default(Span<int>).Length);
s.Slice(0, 2).Fill(-1); Console.WriteLine(a[0] + "" + a[1] + a[2]);
s.Clear(); Console.WriteLine(a.Sum());
