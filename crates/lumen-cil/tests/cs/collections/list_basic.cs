var l = new List<int> { 5, 3, 8, 1 };
l.Add(9); l.AddRange(new[] { 2, 7 }); l.Insert(1, 100);
Console.WriteLine(string.Join(",", l) + " " + l.Count);
l.Remove(100); l.RemoveAt(0); l.RemoveAll(x => x > 8);
Console.WriteLine(string.Join(",", l));
l.Sort(); Console.WriteLine(string.Join(",", l));
l.Reverse(); Console.WriteLine(string.Join(",", l));
Console.WriteLine(l.IndexOf(3) + " " + l.Contains(8) + " " + l.Contains(99) + " " + l.BinarySearch(0));
Console.WriteLine(string.Join(",", l.GetRange(1, 3)) + " " + l.Exists(x => x == 2) + " " + l.Find(x => x < 3) + " " + l.FindLast(x => x < 3) + " " + l.FindIndex(x => x < 3));
var arr = l.ToArray(); l.Clear();
Console.WriteLine(arr.Length + " " + l.Count);
try { _ = l[0]; } catch (ArgumentOutOfRangeException) { Console.WriteLine("oor"); }
var l2 = new List<string>(100); Console.WriteLine(l2.Capacity + " " + l2.Count);
l2.AddRange(new[] { "b", "a" }); l2.Sort((x, y) => y.CompareTo(x)); Console.WriteLine(string.Join("", l2));
