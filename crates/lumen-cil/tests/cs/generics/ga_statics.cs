using System;

Counter<int>.Bump(5);
Counter<string>.Bump("x");
Counter<int>.Bump(6);
Counter<long>.Bump(100L);
Console.WriteLine(Counter<int>.N);
Console.WriteLine(Counter<string>.N);
Console.WriteLine(Counter<long>.N);
Console.WriteLine(Counter<int>.Last);
Console.WriteLine(Counter<string>.Last);
Console.WriteLine(Counter<long>.Last);
Record("viaMethod");
Record("again");
Record(9);
Console.WriteLine(Counter<string>.N);
Console.WriteLine(Counter<string>.Last);
Console.WriteLine(Counter<int>.N);
Console.WriteLine("cctors");
Console.WriteLine(Cfg<int>.V);
Console.WriteLine(Cfg<string>.V);
Console.WriteLine(Cfg<int>.V + 1);
Console.WriteLine(Cfg<object>.V + Cfg<string>.V);

static void Record<T>(T v) => Counter<T>.Bump(v);

class Counter<T>
{
    public static int N;
    public static T Last;
    public static void Bump(T v) { N++; Last = v; }
}

class Cfg<T>
{
    public static int V = Init();
    static int Init() { Console.WriteLine("init"); return 41; }
    static Cfg() { Console.WriteLine("cctor"); }
}
