var d = new Dictionary<int, string>();
for (int i = 0; i < 6; i++) d[i * 7] = "v" + i;
Console.WriteLine(string.Join(",", d.Keys));
d.Remove(14); d.Remove(0); d[100] = "n"; d[200] = "m";
Console.WriteLine(string.Join(",", d.Keys));
var d2 = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase) { ["Key"] = 1 };
Console.WriteLine(d2["KEY"] + " " + d2.ContainsKey("key"));
var d3 = new Dictionary<(int, int), string> { [(1, 2)] = "t" };
Console.WriteLine(d3[(1, 2)]);
