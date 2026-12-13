var a = new[] { 4, 8, 15, 16, 23, 42 };
Console.WriteLine(a.Sum() + " " + a.Min() + " " + a.Max() + " " + a.Average() + " " + a.Count() + " " + a.LongCount(x => x > 10));
Console.WriteLine(a.Aggregate((x, y) => x * 2 + y) + " " + a.Aggregate(100, (acc, x) => acc - x) + " " + a.Aggregate(0, (acc, x) => acc + x, r => r * 2));
Console.WriteLine(a.Any() + " " + a.Any(x => x > 40) + " " + a.All(x => x > 4) + " " + a.Contains(15) + " " + Array.Empty<int>().Any());
Console.WriteLine(a.First() + " " + a.Last() + " " + a.First(x => x > 10) + " " + a.FirstOrDefault(x => x > 100) + " " + a.LastOrDefault(x => x < 10) + " " + a.ElementAt(2) + " " + a.ElementAtOrDefault(99));
Console.WriteLine(a.MaxBy(x => x % 10) + " " + a.MinBy(x => x % 10) + " " + new[] { 1.5, 2.5 }.Sum() + " " + new[] { 1, 2 }.Average());
Console.WriteLine(a.Single(x => x == 42) + " " + Array.Empty<int>().DefaultIfEmpty(-1).First() + " " + Array.Empty<int>().Sum());
try { _ = Array.Empty<int>().Max(); } catch (InvalidOperationException) { Console.WriteLine("max empty"); }
try { _ = a.Single(); } catch (InvalidOperationException) { Console.WriteLine("single many"); }
Console.WriteLine(a.SequenceEqual(new[] { 4, 8, 15, 16, 23, 42 }) + " " + a.Index().Last());
