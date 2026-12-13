var a = new[] { 1, 2, 3, 4 }; var b = new[] { 3, 4, 5, 6 };
Console.WriteLine(string.Join(",", a.Union(b)) + " " + string.Join(",", a.Intersect(b)) + " " + string.Join(",", a.Except(b)) + " " + string.Join(",", a.Concat(b)));
Console.WriteLine(string.Join(",", a.Zip(b, (x, y) => x * y)) + " " + string.Join(",", a.Zip(b)));
var o = new[] { (1, "a"), (2, "b"), (3, "c") }; var i = new[] { (1, "X"), (1, "Y"), (3, "Z") };
Console.WriteLine(string.Join(",", o.Join(i, x => x.Item1, y => y.Item1, (x, y) => x.Item2 + y.Item2)));
Console.WriteLine(string.Join(",", o.GroupJoin(i, x => x.Item1, y => y.Item1, (x, g) => x.Item2 + g.Count())));
Console.WriteLine(string.Join(",", a.Append(9).Prepend(0)) + " " + string.Join(",", Enumerable.Repeat("z", 3)) + " " + string.Join(",", Enumerable.Range(5, 3)));
Console.WriteLine(string.Join("|", a.Chunk(3).Select(c => string.Join(",", c))));
Console.WriteLine(string.Join(",", a.Cast<object>().Select(x => x.GetType().Name).Distinct()));
