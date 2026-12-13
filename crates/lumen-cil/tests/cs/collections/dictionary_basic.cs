var d = new Dictionary<string, int> { ["a"] = 1, ["b"] = 2 };
d["c"] = 3; d["a"] = 10; d.Add("d", 4);
Console.WriteLine(d.Count + " " + d["a"] + " " + d.ContainsKey("z") + " " + d.ContainsValue(4));
Console.WriteLine(d.TryGetValue("b", out var v) + " " + v + " " + d.TryGetValue("q", out var w) + " " + w);
Console.WriteLine(d.Remove("b") + " " + d.Remove("b") + " " + d.Count);
try { d.Add("a", 1); } catch (ArgumentException) { Console.WriteLine("dup"); }
try { _ = d["zzz"]; } catch (KeyNotFoundException) { Console.WriteLine("knf"); }
Console.WriteLine(d.TryAdd("a", 5) + " " + d.TryAdd("e", 5) + " " + d.GetValueOrDefault("nope", -1));
Console.WriteLine(string.Join(",", d.OrderBy(kv => kv.Key).Select(kv => kv.Key + "=" + kv.Value)));
Console.WriteLine(string.Join(",", d.Keys.Order()) + " " + d.Values.Sum());
var counts = new Dictionary<char, int>();
foreach (var c in "mississippi") counts[c] = counts.GetValueOrDefault(c) + 1;
Console.WriteLine(string.Join(",", counts.OrderBy(k => k.Key).Select(k => $"{k.Key}{k.Value}")));
