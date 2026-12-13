P a = new P(1, 2);
P b = a;
b.X = 10;
Console.WriteLine(a.X);
Console.WriteLine(b.X);
Console.WriteLine(a.Sum());
a.Move(5);
Console.WriteLine(a.X);
Console.WriteLine(Mut(a));
Console.WriteLine(a.X);
MutRef(ref a);
Console.WriteLine(a.X);
P c = Make(3, 4);
Console.WriteLine(c.Sum());
Line l = default;
l.A = new P(0, 0);
l.B = new P(3, 4);
Console.WriteLine(l.Len2());
P d = l.B;
d.X = 99;
Console.WriteLine(l.B.X);
l.B.X = 7;
Console.WriteLine(l.B.X + l.A.X);
Line m = l;
m.B.Y = -1;
Console.WriteLine(l.B.Y);
Console.WriteLine(m.B.Y);
P z = default;
Console.WriteLine(z.X + z.Y);
z = a;
a.X = 0;
Console.WriteLine(z.X);
static P Make(int x, int y) { return new P(x, y); }
static int Mut(P p) { p.X = 1000; return p.X; }
static void MutRef(ref P p) { p.X = 2000; }
struct P
{
    public int X;
    public int Y;
    public P(int x, int y) { X = x; Y = y; }
    public int Sum() => X + Y;
    public void Move(int dx) { X += dx; }
}
struct Line
{
    public P A;
    public P B;
    public long Len2() { long dx = B.X - A.X, dy = B.Y - A.Y; return dx * dx + dy * dy; }
}