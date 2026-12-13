string? s = null;
Console.WriteLine(s?.Length);
Console.WriteLine((s?.Length ?? -1));
s ??= "set";
Console.WriteLine(s);
int? n = null;
Console.WriteLine(n.HasValue + " " + (n ?? 7) + " " + n.GetValueOrDefault());
n = 4;
Console.WriteLine(n + 1);
int? m = null;
Console.WriteLine((n + m) == null);
Console.WriteLine(n > m);
Console.WriteLine(n < m);
Console.WriteLine(n != m);
try { Console.WriteLine(m.Value); } catch (InvalidOperationException) { Console.WriteLine("IOE"); }
C? c = null;
try { Console.WriteLine(c.F); } catch (NullReferenceException) { Console.WriteLine("NRE"); }
try { c.M(); } catch (NullReferenceException) { Console.WriteLine("NRE2"); }
class C { public int F; public void M() { } }
