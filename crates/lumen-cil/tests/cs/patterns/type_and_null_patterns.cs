object[] os = { 1, 2L, "str", 3.5, null, 'c', new int[] { 1 }, DayOfWeek.Monday, new List<int>(), (1, 2) };
foreach (var o in os) Console.Write(T(o) + " ");
Console.WriteLine();
static string T(object? o) => o switch { int i when i > 0 => "pos" + i, int => "int", long l => "long" + l, string s => "s" + s.Length, double d => "d" + d, null => "null", char => "ch", int[] a => "arr" + a.Length, Enum e => "enum" + e, System.Collections.ICollection c => "coll" + c.Count, ValueTuple<int, int> => "tup", _ => "?" };
object x = 5;
Console.WriteLine((x is int n && n > 3) + " " + (x is not string) + " " + (x is null) + " " + (x is not null) + " " + (x is int or long) + " " + (x is > 3 and < 10));
if (x is not int m) { Console.WriteLine("no"); } else { Console.WriteLine("m=" + m); }
string? s = null; Console.WriteLine(s is null ? "null" : s.Length.ToString());
