object[] os = new string[] { "a", "b" };
Console.WriteLine(os.Length + " " + os.GetType().Name);
try { os[0] = 5; } catch (ArrayTypeMismatchException) { Console.WriteLine("ATME"); }
var d = new double[2]; var b = new bool[2]; var s = new string[2]; var c = new char[2]; var st = new S[2]; var n = new int?[2];
Console.WriteLine(d[0] + " " + b[1] + " " + (s[0] == null) + " " + (int)c[0] + " " + st[1].X + " " + n[0].HasValue);
int[] a = { 1, 2, 3 }; IEnumerable<int> e = a; ICollection<int> ic = a; IList<int> il = a; IReadOnlyList<int> irl = a;
Console.WriteLine(ic.Count + " " + il[1] + " " + irl[2] + " " + e.Sum() + " " + ic.IsReadOnly + " " + il.Contains(3));
Console.WriteLine(a is System.Collections.IList);
Array arr = a; Console.WriteLine(arr.GetValue(1) + " " + arr.Length + " " + arr.GetType().GetElementType());
Console.WriteLine(a.Equals(new[] { 1, 2, 3 }) + " " + a.SequenceEqual(new[] { 1, 2, 3 }) + " " + ((System.Collections.IStructuralEquatable)a).Equals(new[] { 1, 2, 3 }, EqualityComparer<int>.Default));
struct S { public int X; }
