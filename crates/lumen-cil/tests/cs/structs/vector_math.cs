var a = new Vec2(1, 2); var b = new Vec2(3, 4);
Console.WriteLine(a + b);
Console.WriteLine(a * 2f);
Console.WriteLine(Vec2.Dot(a, b));
Console.WriteLine(b.Length);
Console.WriteLine(Vec2.Normalize(b));
Console.WriteLine(Vec2.Lerp(a, b, 0.25f));
Console.WriteLine(a == new Vec2(1, 2));
Console.WriteLine(Vec2.Zero);
struct Vec2(float x, float y) : IEquatable<Vec2> {
    public float X = x, Y = y;
    public static readonly Vec2 Zero = default;
    public float Length => MathF.Sqrt(X * X + Y * Y);
    public static Vec2 operator +(Vec2 a, Vec2 b) => new(a.X + b.X, a.Y + b.Y);
    public static Vec2 operator *(Vec2 a, float k) => new(a.X * k, a.Y * k);
    public static bool operator ==(Vec2 a, Vec2 b) => a.X == b.X && a.Y == b.Y;
    public static bool operator !=(Vec2 a, Vec2 b) => !(a == b);
    public bool Equals(Vec2 o) => this == o;
    public override bool Equals(object? o) => o is Vec2 v && this == v;
    public override int GetHashCode() => HashCode.Combine(X, Y);
    public static float Dot(Vec2 a, Vec2 b) => a.X * b.X + a.Y * b.Y;
    public static Vec2 Normalize(Vec2 v) { var l = v.Length; return new(v.X / l, v.Y / l); }
    public static Vec2 Lerp(Vec2 a, Vec2 b, float t) => new(a.X + (b.X - a.X) * t, a.Y + (b.Y - a.Y) * t);
    public override string ToString() => $"({X:F2}, {Y:F2})";
}
