IEnumerable<int> G() { try { Console.WriteLine("start"); yield return 1; yield return 2; yield return 3; } finally { Console.WriteLine("cleanup"); } }
foreach (var x in G()) { Console.WriteLine(x); if (x == 2) break; }
Console.WriteLine("---");
Console.WriteLine(G().First());
Console.WriteLine("---");
foreach (var x in G()) { }
var e = G().GetEnumerator(); e.MoveNext(); e.Dispose(); Console.WriteLine("disposed early");
IEnumerable<int> H() { using var d = new D(); yield return 1; yield return 2; }
foreach (var x in H().Take(1)) Console.WriteLine("h" + x);
class D : IDisposable { public void Dispose() => Console.WriteLine("D disposed"); }
