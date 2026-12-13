var a = new V(1, 2); var b = new V(3, 4);
Console.WriteLine(a + b);
Console.WriteLine(a - b);
Console.WriteLine(-a);
Console.WriteLine(a * 3);
Console.WriteLine(a == new V(1, 2));
Console.WriteLine(a < b);
Console.WriteLine((int)a);
Console.WriteLine((V)5);
Console.WriteLine(a++);
Console.WriteLine(a);
Console.WriteLine(!a);
a += b;
Console.WriteLine(a);
record V(int X, int Y) {
    public static V operator +(V a, V b) => new(a.X + b.X, a.Y + b.Y);
    public static V operator -(V a, V b) => new(a.X - b.X, a.Y - b.Y);
    public static V operator -(V a) => new(-a.X, -a.Y);
    public static V operator *(V a, int k) => new(a.X * k, a.Y * k);
    public static bool operator <(V a, V b) => a.X < b.X;
    public static bool operator >(V a, V b) => a.X > b.X;
    public static explicit operator int(V a) => a.X + a.Y;
    public static implicit operator V(int k) => new(k, k);
    public static V operator ++(V a) => new(a.X + 1, a.Y + 1);
    public static bool operator !(V a) => a.X == 0;
}
