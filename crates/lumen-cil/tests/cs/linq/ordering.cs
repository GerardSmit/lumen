var p = new[] { ("bob", 30), ("al", 25), ("cy", 30), ("di", 25), ("ed", 20) };
Console.WriteLine(string.Join(",", p.OrderBy(x => x.Item2).Select(x => x.Item1)));
Console.WriteLine(string.Join(",", p.OrderByDescending(x => x.Item2).ThenBy(x => x.Item1).Select(x => x.Item1)));
Console.WriteLine(string.Join(",", p.OrderBy(x => x.Item2).ThenByDescending(x => x.Item1).Select(x => x.Item1)));
Console.WriteLine(string.Join(",", new[] { 3, 1, 2 }.Order()) + " " + string.Join(",", new[] { 3, 1, 2 }.OrderDescending()) + " " + string.Join(",", new[] { 1, 2, 3 }.Reverse()));
Console.WriteLine(string.Join(",", new[] { "b", "A", "c" }.OrderBy(s => s, StringComparer.Ordinal)) + " " + string.Join(",", new[] { "b", "A", "c" }.OrderBy(s => s, StringComparer.OrdinalIgnoreCase)));
Console.WriteLine(string.Join(",", p.OrderBy(x => x.Item2 == 30 ? 0 : 1).Select(x => x.Item1)));
