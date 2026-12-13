using System;

Console.WriteLine(Kind<int>());
Console.WriteLine(Kind<long>());
Console.WriteLine(Kind<string>());
Console.WriteLine(Kind<double>());
Console.WriteLine(Cat<int>());
Console.WriteLine(Cat<string>());
Console.WriteLine(Probe<int>());
Console.WriteLine(Size<int>() + Size<long>() + Size<string>());

static string Kind<T>()
{
    if (typeof(T) == typeof(int)) return "int";
    if (typeof(T) == typeof(long)) return "long";
    if (typeof(T) != typeof(double)) return "other";
    return "double";
}

static string Cat<T>() => typeof(T).IsValueType ? "value" : "ref";

static int Probe<T>()
{
    if (typeof(T) == typeof(int)) return 1;
    var o = new object();
    return o.GetHashCode();
}

static int Size<T>()
{
    if (typeof(T) == typeof(int)) return 4;
    if (typeof(T) == typeof(long)) return 8;
    return 100;
}
