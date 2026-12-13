using System;

Console.WriteLine(Id(5));
Console.WriteLine(Id(7L));
Console.WriteLine(Id("hello"));
Console.WriteLine(Id(2.5));
Console.WriteLine(Pick(true, "a", "b"));
Console.WriteLine(Pick(false, 1, 2));
Console.WriteLine(Pick(true, 1.5, 2.5));
Console.WriteLine(Through(11));
Console.WriteLine(Through("via"));
Console.WriteLine(Depth<int, string>(3));
Console.WriteLine(Depth<string, string>(2));

static T Id<T>(T t) => t;
static T Pick<T>(bool first, T a, T b) => first ? a : b;
static T Through<T>(T t) => Id(t);
static int Depth<A, B>(int n) => n == 0 ? 0 : 1 + Depth<B, A>(n - 1);
