var w = new[] { "apple", "avocado", "banana", "blueberry", "cherry", "apricot" };
foreach (var g in w.GroupBy(s => s[0])) Console.WriteLine(g.Key + ": " + string.Join(",", g) + " (" + g.Count() + ")");
Console.WriteLine(string.Join(";", w.GroupBy(s => s.Length, (k, g) => k + "=" + g.Count()).OrderBy(s => s)));
var lk = w.ToLookup(s => s.Length > 6);
Console.WriteLine(lk[true].Count() + " " + lk[false].Count());
var d = w.ToDictionary(s => s, s => s.Length);
Console.WriteLine(d["banana"] + " " + d.Count);
Console.WriteLine(string.Join(",", w.GroupBy(s => s[0]).Select(g => g.Key + "" + g.Max(s => s.Length))));
Console.WriteLine(string.Join(",", w.Select(s => s[0]).Distinct()) + " " + w.DistinctBy(s => s.Length).Count());
