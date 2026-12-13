using System.Numerics;
using System.Text;

// The allowed-API profile of the trimmed framework: collections, LINQ, text, numerics, Math,
// Span and Task. Everything reachable from here is kept; a script that uses an API outside the
// profile fails with a missing-method error naming it.
static class Profile
{
    static int Main(string[] args)
    {
        var list = new List<int>(); list.Add(1); list.Sort(); list.BinarySearch(1);
        var dict = new Dictionary<string, int>(); dict["a"] = 1; dict.TryGetValue("a", out _);
        var set = new HashSet<string> { "a" }; var queue = new Queue<int>(); var stack = new Stack<int>();
        var sorted = new SortedDictionary<int, int>(); var linked = new LinkedList<int>();
        var total = list.Where(x => x > 0).Select(x => x * 2).OrderBy(x => x).ThenBy(x => x).GroupBy(x => x).ToList().Count
                  + list.Sum() + list.Max() + list.Min() + list.Count(x => x > 1) + (list.Any() ? 1 : 0) + list.Concat(list).Distinct().Count()
                  + list.Zip(list, (a, b) => a + b).Count() + list.Skip(1).Take(2).Count() + list.First() + list.ToArray().Length
                  + (int)list.Average() + list.Aggregate(0, (a, b) => a + b) + dict.ToDictionary(p => p.Key, p => p.Value).Count;
        var sb = new StringBuilder(); sb.Append(1).Append('x').Append("y").AppendLine().AppendFormat("{0:N2}", 1.5); var s = sb.ToString();
        s = string.Join(",", new[] { "a", "b" }) + $"{total:D3}" + s.ToUpperInvariant().Trim().Replace("A", "b").Substring(0, 1);
        total += s.Split(',').Length + s.IndexOf('a') + s.CompareTo("x") + string.Compare(s, "y", StringComparison.Ordinal) + (s.Contains("a") ? 1 : 0)
              + int.Parse("42") + (int.TryParse("1", out var v) ? v : 0) + (int)double.Parse("1.5") + Convert.ToInt32("7") + (int)Convert.ToDouble("2.5");
        total += (int)(Math.Sqrt(2) + Math.Sin(1) + Math.Pow(2, 3) + Math.Abs(-1) + Math.Floor(1.5) + Math.Round(2.5) + Math.Max(1, 2) + Math.Atan2(1, 1) + MathF.Cos(1f));
        Span<int> span = stackalloc int[4]; span.Fill(1); span.Slice(1).CopyTo(span); span.Sort(); span.Reverse();
        ReadOnlySpan<char> chars = "abc"; total += chars.IndexOf('b') + span.IndexOf(1) + MemoryExtensions.SequenceEqual(chars, "abc") .GetHashCode();
        var vec = new Vector3(1, 2, 3); total += (int)Vector3.Dot(vec, vec) + (int)Matrix4x4.Identity.M11 + (int)Quaternion.Identity.W + (int)(new Vector2(1, 2).Length());
        var big = BigInteger.Parse("123456789012345678901234567890") * 2; total += (int)(big % 1000);
        var task = Task.Run(() => total); total += task.Result; Task.WhenAll(task, Task.Delay(1)).Wait(); Task.Delay(1).GetAwaiter().GetResult();
        var rnd = new Random(1); total += rnd.Next(10); total += Guid.NewGuid().ToByteArray().Length; total += (int)DateTime.UtcNow.Ticks;
        var sw = System.Diagnostics.Stopwatch.StartNew(); total += (int)sw.ElapsedTicks; total += Environment.ProcessorCount;
        try { throw new InvalidOperationException("x"); } catch (Exception e) { total += e.Message.Length; }
        Console.WriteLine(total); Console.Out.Flush(); GC.Collect();
        return args.Length;
    }
}
