Console.WriteLine("start");
var t = Lazy.Touch();
Console.WriteLine("after touch " + t);
Console.WriteLine(Lazy.Value);
static class Lazy { static Lazy() { Console.WriteLine("Lazy cctor"); } public static int Value = Make(); static int Make() { Console.WriteLine("Lazy init"); return 5; } public static int Touch() => 1; }
