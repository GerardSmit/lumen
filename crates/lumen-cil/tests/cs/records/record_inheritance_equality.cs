Base b = new Derived(1, 2); Base c = new Derived(1, 2); Base d = new Derived(1, 3); Base e = new Base(1);
Console.WriteLine((b == c) + " " + (b == d) + " " + (b == e) + " " + b.Equals(e) + " " + e.Equals(b));
Console.WriteLine(b + " " + e);
Console.WriteLine(b is Derived { Y: 2 } && e is not Derived);
Console.WriteLine(((Base)new Derived(5, 6) with { X = 7 }));
record Base(int X);
record Derived(int X, int Y) : Base(X);
