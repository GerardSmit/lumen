Console.WriteLine(Outer.Inner.F() + " " + Outer.Nested.G());
Console.WriteLine(Outer.Count);
Console.WriteLine(Calc(4));
static int Calc(int x) { static int Sq(int v) => v * v; return Sq(x) + Sq(x + 1); }
class Outer { public static int Count = 3; public class Inner { public static int F() => Count * 2; } public static class Nested { public static string G() => "n" + Count; } }
