// features: runtime-async
static async ValueTask<T> Id<T>(T v, bool yield) { if (yield) await Task.Yield(); return v; }
Console.WriteLine(await Id(1, false) + " " + await Id("s", true) + " " + await Id(2.5, true));
static async Task<T> Max<T>(T a, T b) where T : IComparable<T> { await Task.Yield(); return a.CompareTo(b) >= 0 ? a : b; }
Console.WriteLine(await Max(3, 9) + " " + await Max("b", "a"));
