var set = new HashSet<K>(); set.Add(new K(1)); set.Add(new K(1)); set.Add(new K(2));
Console.WriteLine(set.Count);
var d = new Dictionary<K, string> { [new K(1)] = "a" };
Console.WriteLine(d[new K(1)]);
Console.WriteLine(d.ContainsKey(new K(3)));
Console.WriteLine(new K(1).Equals((object)new K(1)));
class K(int v) : IEquatable<K> { public int V => v; public bool Equals(K? o) => o != null && o.V == v; public override bool Equals(object? o) => Equals(o as K); public override int GetHashCode() => v; }
