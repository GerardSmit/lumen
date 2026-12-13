using System;

var a = new Plain(1, 2);
var b = new Plain(1, 2);
var c = new Plain(1, 3);
Console.WriteLine(a.Equals(b));
Console.WriteLine(a.Equals(c));
Console.WriteLine(a.Equals(null));
Console.WriteLine(a.Equals((object)new Other(1, 2)));
Console.WriteLine(a.GetHashCode() == b.GetHashCode());

var n1 = new Named("x", 1.5);
var n2 = new Named("x", 1.5);
var n3 = new Named("y", 1.5);
Console.WriteLine(n1.Equals(n2));
Console.WriteLine(n1.Equals(n3));
Console.WriteLine(n1.GetHashCode() == n2.GetHashCode());

var d1 = new Wrap(new Plain(4, 5), double.NaN);
var d2 = new Wrap(new Plain(4, 5), double.NaN);
Console.WriteLine(d1.Equals(d2));
Console.WriteLine(d1.Equals(new Wrap(new Plain(4, 6), double.NaN)));

int? some = 7;
int? none = null;
object boxedSome = some;
object boxedNone = none;
Console.WriteLine(boxedSome.GetType() == typeof(int));
Console.WriteLine(boxedNone == null);
Console.WriteLine((int?)boxedSome);
Console.WriteLine(((int?)boxedNone).HasValue);
Console.WriteLine(some.HasValue);
Console.WriteLine(some.Value);
Console.WriteLine(none.GetValueOrDefault(-1));
Plain? maybe = a;
object boxedPlain = maybe;
Console.WriteLine(boxedPlain is Plain);
Console.WriteLine(((Plain?)boxedPlain)!.Value.Y);
Console.WriteLine(boxedSome is int);

struct Plain
{
    public int X, Y;
    public Plain(int x, int y) { X = x; Y = y; }
}
struct Other
{
    public int X, Y;
    public Other(int x, int y) { X = x; Y = y; }
}
struct Named
{
    public string Name;
    public double Value;
    public Named(string n, double v) { Name = n; Value = v; }
}
struct Wrap
{
    public Plain P;
    public double D;
    public Wrap(Plain p, double d) { P = p; D = d; }
}
