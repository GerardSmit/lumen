var l = new List<int> { 1, 2, 3 };
try { foreach (var x in l) if (x == 2) l.Remove(x); } catch (InvalidOperationException) { Console.WriteLine("IOE"); }
Console.WriteLine(string.Join(",", l));
for (int i = l.Count - 1; i >= 0; i--) if (l[i] == 1) l.RemoveAt(i);
Console.WriteLine(string.Join(",", l));
var copy = new List<int>(new[] { 1, 2, 3 });
foreach (var x in copy.ToList()) if (x % 2 == 1) copy.Remove(x);
Console.WriteLine(string.Join(",", copy));
var e = new List<int> { 1 }.GetEnumerator();
Console.WriteLine(e.MoveNext() + " " + e.Current + " " + e.MoveNext());
