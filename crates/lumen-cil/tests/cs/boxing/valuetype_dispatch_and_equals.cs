object a = 1, b = 1L, c = (short)1;
Console.WriteLine(a.Equals(b) + " " + a.Equals(c) + " " + ((long)(int)a == (long)b) + " " + (a.GetHashCode() == b.GetHashCode()));
Console.WriteLine(((IComparable)a).CompareTo(2) + " " + Comparer<object>.Default.Compare(a, 2));
try { Comparer<object>.Default.Compare(a, b); } catch (ArgumentException) { Console.WriteLine("AE"); }
Console.WriteLine(EqualityComparer<object>.Default.Equals(a, 1) + " " + object.Equals(a, 1) + " " + (a == (object)1));
Console.WriteLine(new S(1).Equals(new S(1)) + " " + ((object)new S(1)).Equals(new S(1)) + " " + new S(1).GetType().Name);
Console.WriteLine(((ValueType)new S(1)).GetHashCode() == new S(1).GetHashCode());
struct S(int v) { public int V = v; }
