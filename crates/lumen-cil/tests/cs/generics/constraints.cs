Console.WriteLine(Max(3, 9) + " " + Max("a", "b") + " " + Max(2.5, 1.5));
Console.WriteLine(Make<List<int>>().Count);
Console.WriteLine(IsNull<string?>(null) + " " + IsNull(3));
Console.WriteLine(Describe(new Impl()));
static T Max<T>(T a, T b) where T : IComparable<T> => a.CompareTo(b) >= 0 ? a : b;
static T Make<T>() where T : new() => new T();
static bool IsNull<T>(T v) => v == null;
static string Describe<T>(T t) where T : IThing, new() => t.Name + new T().Name;
interface IThing { string Name { get; } }
class Impl : IThing { public string Name => "impl"; }
