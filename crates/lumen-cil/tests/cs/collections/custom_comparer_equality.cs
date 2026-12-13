var d = new Dictionary<string, int>(new LenCmp()) { ["ab"] = 1 };
Console.WriteLine(d.ContainsKey("zz") + " " + d.ContainsKey("zzz"));
d["cd"] = 5; Console.WriteLine(d.Count + " " + d["xy"]);
var l = new List<string> { "ccc", "a", "bb" };
l.Sort(Comparer<string>.Create((x, y) => x.Length - y.Length)); Console.WriteLine(string.Join(",", l));
var set = new HashSet<int>(EqualityComparer<int>.Create((a, b) => a % 10 == b % 10, a => a % 10)) { 1, 11, 21, 2 };
Console.WriteLine(set.Count);
class LenCmp : IEqualityComparer<string> { public bool Equals(string? a, string? b) => a!.Length == b!.Length; public int GetHashCode(string s) => s.Length; }
