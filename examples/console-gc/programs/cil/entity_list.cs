using System;
using System.Collections.Generic;

struct Vector2
{
    public double X, Y;
    public Vector2(double x, double y) { X = x; Y = y; }
}

struct Pair
{
    public int A;
    public string B;
}

interface IShape { double Area(Vector2 v); }
class Box : IShape { public double Area(Vector2 v) => v.X * v.Y; }
class Triangle : IShape { public double Area(Vector2 v) => v.X * v.Y / 2; }

class Entity
{
    public string Name;
    public Vector2 Position;
    public Entity(string name, Vector2 position) { Name = name; Position = position; }
}

static class Program
{
    static int Derive(int n)
    {
        int s = 3;
        for (int i = 0; i < n; ++i) s = (s * 7 + i) % 11;
        return s;
    }

    static List<Vector2> Grow(int count)
    {
        var list = new List<Vector2>();
        for (int i = 0; i < count; ++i) list.Add(new Vector2(Derive(i), i * 2 + 1));
        return list;
    }

    static void Nudge(List<Vector2> list, int index, double dx)
    {
        Vector2 copy = list[index];
        copy.X += dx;
        list[index] = copy;
    }

    static void Report(int count, IShape shape)
    {
        List<Vector2> list = Grow(count);
        Vector2 before = list[count - 1];
        Nudge(list, count - 1, Derive(count) + 0.5);
        Console.WriteLine(list.Count + " " + before.X + " " + list[count - 1].X);

        var entities = new Dictionary<string, Entity>();
        for (int i = 0; i < list.Count; ++i) entities["e" + i] = new Entity("e" + i, list[i]);
        Entity found = entities["e" + (count - 1)];
        Console.WriteLine($"{found.Name}: {found.Position.X}, {found.Position.Y}");
        Console.WriteLine(shape.Area(found.Position));
        Console.WriteLine(entities.ContainsKey("e" + count));
    }

    static void Main()
    {
        int small = Derive(2) % 3 + 2;
        int large = Derive(5) + 6;
        Report(small, new Box());
        Report(large, new Triangle());

        var pairs = new List<Pair>();
        for (int i = 0; i < small; ++i) pairs.Add(new Pair { A = Derive(i), B = "p" + i });
        Pair first = pairs[0];
        first.A += 100;
        Console.WriteLine(pairs[0].A + " " + first.A + " " + pairs[pairs.Count - 1].B);
    }
}
