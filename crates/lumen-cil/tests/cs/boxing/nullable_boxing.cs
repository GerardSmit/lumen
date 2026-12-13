int? a = 5; int? b = null;
object oa = a, ob = b;
Console.WriteLine(oa.GetType().Name + " " + (ob == null));
Console.WriteLine(oa is int);
Console.WriteLine(oa is int? );
Console.WriteLine(((int?)oa) + " " + ((int?)ob == null));
try { int x = (int)ob; } catch (NullReferenceException) { Console.WriteLine("NRE unbox null"); }
int y = (int)(int?)oa!;
Console.WriteLine(y);
Console.WriteLine(a.Equals(5) + " " + b.Equals(null) + " " + a.Equals(null));
Console.WriteLine(a.GetHashCode() + " " + b.GetHashCode());
Console.WriteLine(a.ToString() + "|" + b.ToString() + "|");
Console.WriteLine(oa.Equals(5));
Console.WriteLine(Nullable.GetUnderlyingType(typeof(int?)) + " " + (Nullable.GetUnderlyingType(typeof(int)) == null));
