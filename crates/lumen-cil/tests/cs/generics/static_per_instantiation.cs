Console.WriteLine(Cnt<int>.Next() + " " + Cnt<int>.Next() + " " + Cnt<string>.Next() + " " + Cnt<int>.Next() + " " + Cnt<string>.Next());
Console.WriteLine(Cnt<List<int>>.Next() + " " + Cnt<List<string>>.Next());
Console.WriteLine(Cnt<int>.Init + Cnt<string>.Init);
static class Cnt<T> { static int n; public static string Init = typeof(T).Name; public static int Next() => ++n; }
