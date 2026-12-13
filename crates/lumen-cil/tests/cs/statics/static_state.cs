for (int i = 0; i < 3; i++) Reg.Add("n" + i);
Console.WriteLine(Reg.Count + " " + string.Join(",", Reg.All));
Reg.Clear();
Console.WriteLine(Reg.Count);
Console.WriteLine(Id.Next() + " " + Id.Next() + " " + Id.Next());
static class Reg { static readonly List<string> l = new(); public static void Add(string s) => l.Add(s); public static int Count => l.Count; public static IEnumerable<string> All => l; public static void Clear() => l.Clear(); }
static class Id { static int n = 100; public static int Next() => n++; }
