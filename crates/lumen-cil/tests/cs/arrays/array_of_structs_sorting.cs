var p = new P[] { new(3, "c"), new(1, "a"), new(2, "b"), new(1, "z") };
Array.Sort(p, (x, y) => x.K != y.K ? x.K.CompareTo(y.K) : string.CompareOrdinal(y.N, x.N));
Console.WriteLine(string.Join(",", p.Select(x => x.K + x.N)));
var q = p.OrderByDescending(x => x.K).ThenBy(x => x.N).ToArray(); Console.WriteLine(string.Join(",", q.Select(x => x.K + x.N)));
p[0].K = 100; Console.WriteLine(p[0].K + " " + q[^1].K);
for (int i = 0; i < p.Length; i++) p[i].K *= 2; Console.WriteLine(string.Join(",", p.Select(x => x.K)));
foreach (ref var x in p.AsSpan()) x.K = 0; Console.WriteLine(p.Sum(x => x.K));
struct P(int k, string n) { public int K = k; public string N = n; }
