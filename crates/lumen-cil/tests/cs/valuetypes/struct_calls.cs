using System;

var a = new Pt(3, 4);
Console.WriteLine(a.ToString());
Console.WriteLine(a);
object o = a;
Console.WriteLine(o.ToString());
Console.WriteLine(a.Equals((object)new Pt(3, 4)));
Console.WriteLine(a.Equals((object)new Pt(3, 5)));
Console.WriteLine(a.GetHashCode());
IShape s = a;
Console.WriteLine(s.Area());
a.Scale(2);
Console.WriteLine(a.X);
Console.WriteLine(s.Area());
Console.WriteLine(Describe(a));

static int Describe(IShape s) => s.Area() + 1;

interface IShape { int Area(); }
struct Pt : IShape
{
    public int X, Y;
    public Pt(int x, int y) { X = x; Y = y; }
    public int Area() => X * Y;
    public void Scale(int k) { X *= k; Y *= k; }
    public override string ToString() => "Pt";
    public override bool Equals(object obj) => obj is Pt p && p.X == X && p.Y == Y;
    public override int GetHashCode() => X * 31 + Y;
}
