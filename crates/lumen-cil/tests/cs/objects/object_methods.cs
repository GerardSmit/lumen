var a = new Pt(1, 2); var b = new Pt(1, 2);
Console.WriteLine(a.Equals(b));
Console.WriteLine(a == b);
Console.WriteLine(ReferenceEquals(a, b));
Console.WriteLine(a.GetHashCode() == b.GetHashCode());
Console.WriteLine(a.ToString());
object o = null;
Console.WriteLine(o?.ToString() ?? "null");
Console.WriteLine(string.Concat("x", o, "y"));
Console.WriteLine(object.Equals(null, null) + " " + object.Equals(a, null));
class Pt(int x, int y) {
    public int X => x; public int Y => y;
    public override bool Equals(object? o) => o is Pt p && p.X == x && p.Y == y;
    public override int GetHashCode() => x * 31 + y;
    public override string ToString() => $"({x},{y})";
    public static bool operator ==(Pt a, Pt b) => a.Equals(b);
    public static bool operator !=(Pt a, Pt b) => !a.Equals(b);
}
