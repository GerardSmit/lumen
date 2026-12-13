using System;
using System.Numerics;

Console.WriteLine(Sum(3, 4));
Console.WriteLine(Sum(30L, 12L));
Console.WriteLine(Sum(1.5, 2.25));
Console.WriteLine(Zero<int>());
Console.WriteLine(Zero<double>());
Console.WriteLine(Twice(21));
Console.WriteLine(Twice(0.5f));
Console.WriteLine(Gt(5, 3));
Console.WriteLine(Gt(2L, 3L));
Console.WriteLine(Mix(6, 7));

static T Sum<T>(T a, T b) where T : INumber<T> => a + b;
static T Zero<T>() where T : INumberBase<T> => T.Zero;
static T Twice<T>(T x) where T : IAdditionOperators<T, T, T> => x + x;
static bool Gt<T>(T a, T b) where T : IComparisonOperators<T, T, bool> => a > b;
static T Mix<T>(T a, T b) where T : INumber<T> => a * b + T.One;
