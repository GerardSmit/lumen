var l = new List<int> { 1, 2, 3 };
int calls = 0;
var q = l.Where(x => { calls++; return x > 1; });
Console.WriteLine(calls);
l.Add(4);
Console.WriteLine(string.Join(",", q) + " " + calls);
var snap = q.ToList(); l.Add(5);
Console.WriteLine(snap.Count + " " + q.Count());
IEnumerable<int> Gen() { Console.WriteLine("gen start"); yield return 1; Console.WriteLine("gen mid"); yield return 2; Console.WriteLine("gen end"); }
var g = Gen();
Console.WriteLine("created");
Console.WriteLine(g.First());
foreach (var x in Gen().Take(1)) Console.WriteLine("got " + x);
