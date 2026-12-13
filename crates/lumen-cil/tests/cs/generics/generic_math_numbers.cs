using System.Numerics;
Console.WriteLine(Square(5) + " " + Square(2.5) + " " + Square(3L) + " " + Square((byte)4) + " " + Square(1.5f));
Console.WriteLine(Avg(new[] { 1, 2, 4 }));
Console.WriteLine(Avg(new[] { 1.0, 2.0, 4.0 }));
Console.WriteLine(int.MaxValue + " " + Lim<int>.Max() + " " + Lim<long>.Max() + " " + Lim<byte>.Max());
Console.WriteLine(T2<int>(7) + " " + T2<double>(7));
static T Square<T>(T x) where T : INumber<T> => x * x;
static double Avg<T>(T[] a) where T : INumber<T> { T s = T.Zero; foreach (var v in a) s += v; return double.CreateChecked(s) / a.Length; }
static string T2<T>(int v) where T : INumber<T> => T.CreateChecked(v).ToString()!;
static class Lim<T> where T : IMinMaxValue<T> { public static T Max() => T.MaxValue; }
