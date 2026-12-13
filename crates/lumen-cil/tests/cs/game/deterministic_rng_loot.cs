var r = new Lcg(42);
Console.WriteLine(string.Join(",", Enumerable.Range(0, 8).Select(_ => r.Next(100))));
Console.WriteLine(r.NextFloat().ToString("F6") + " " + r.NextDouble().ToString("F6"));
var table = new[] { ("common", 60), ("rare", 30), ("epic", 9), ("legend", 1) };
var drops = new Dictionary<string, int>(); for (int i = 0; i < 10000; i++) { int roll = r.Next(100), acc = 0; foreach (var (n, w) in table) { acc += w; if (roll < acc) { drops[n] = drops.GetValueOrDefault(n) + 1; break; } } }
foreach (var (n, _) in table) Console.WriteLine(n + " " + drops.GetValueOrDefault(n));
var deck = Enumerable.Range(1, 10).ToArray(); for (int i = deck.Length - 1; i > 0; i--) { int j = r.Next(i + 1); (deck[i], deck[j]) = (deck[j], deck[i]); }
Console.WriteLine(string.Join(" ", deck));
class Lcg(uint seed) { uint s = seed; public uint NextU() { s = s * 1664525 + 1013904223; return s; } public int Next(int n) => (int)((NextU() >> 8) % (uint)n); public float NextFloat() => (NextU() >> 8) / 16777216f; public double NextDouble() => NextU() / 4294967296.0; }
