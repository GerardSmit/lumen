using System;

int caught = 0;
for (int i = 0; i < 2000; i++)
{
    try
    {
        Boom(new P(i, 1));
    }
    catch (InvalidOperationException)
    {
        caught++;
    }
}
Console.WriteLine(caught);
P p = new P(1, 2);
try
{
    p.X = 5;
    Boom(p);
}
catch (InvalidOperationException e)
{
    Console.WriteLine(e.Message);
}
finally
{
    p.Y = 9;
}
Console.WriteLine(p.X + p.Y);

static void Boom(P p)
{
    P local = p;
    local.X += 1;
    Deeper(local, new P(3, 4));
}
static void Deeper(P a, P b)
{
    P c = new P(a.X + b.X, a.Y + b.Y);
    if (c.X >= 0) throw new InvalidOperationException("boom");
}
struct P
{
    public int X, Y;
    public P(int x, int y) { X = x; Y = y; }
}
