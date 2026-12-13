Func0 next = new Counter().Next;
Console.WriteLine(next());
Console.WriteLine(next());
Counter c = new Counter();
Func0 a = c.Next;
Func0 b = c.Next;
Console.WriteLine(a());
Console.WriteLine(b());
Shape s = new Square();
Func0 area = s.Area;
Console.WriteLine(area());
Shape t = new Shape();
Func0 area2 = t.Area;
Console.WriteLine(area2());
Func1 twice = new Scaler(2).Apply;
Console.WriteLine(twice(21));
Console.WriteLine(Run(new Scaler(5).Apply, 3));
Func1 stat = Scaler.Negate;
Console.WriteLine(stat(4));

static int Run(Func1 f, int x) => f(f(x));

delegate int Func0();
delegate int Func1(int x);

class Counter
{
    int n;
    public int Next() { n += 1; return n; }
}

class Shape
{
    public virtual int Area() => 1;
}

class Square : Shape
{
    public override int Area() => 4;
}

class Scaler
{
    readonly int k;
    public Scaler(int k) { this.k = k; }
    public int Apply(int x) => x * k;
    public static int Negate(int x) => -x;
}
