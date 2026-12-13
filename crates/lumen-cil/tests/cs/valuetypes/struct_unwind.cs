using System;

int caught = 0;
long sum = 0;
for (int i = 0; i < 60000; i++)
{
    try
    {
        Descend(i, 24);
    }
    catch (InvalidOperationException e)
    {
        caught++;
        sum += e.Message.Length;
    }
}
Console.WriteLine(caught);
Console.WriteLine(sum > 0);

Tag t = Make("alpha");
try
{
    Descend(1, 6);
}
catch (InvalidOperationException)
{
}
finally
{
    t = Make("beta");
}
Console.WriteLine(t.Name);
Console.WriteLine(Keep(3).Name);

static Tag Keep(int n)
{
    Tag tag = Make("keep");
    for (int i = 0; i < n; i++)
    {
        try { Descend(i, 4); }
        catch (InvalidOperationException) { tag.Count++; }
    }
    return tag;
}

static void Descend(int n, int depth)
{
    Tag a = Make("frame");
    Pair b = new Pair(n, depth);
    if (depth == 0) throw new InvalidOperationException("bottom");
    a.Count += b.A;
    Descend(n + 1, depth - 1);
    b.A += a.Count;
}

static Tag Make(string s)
{
    Tag t = default;
    t.Name = s;
    return t;
}

struct Tag
{
    public string Name;
    public int Count;
}

struct Pair
{
    public int A, B;
    public Pair(int a, int b) { A = a; B = b; }
}
