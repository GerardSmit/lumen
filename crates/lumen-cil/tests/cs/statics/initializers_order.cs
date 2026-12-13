Console.WriteLine("main start");
Console.WriteLine(A.X);
Console.WriteLine(B.Y);
Console.WriteLine(A.X + B.Y);
class A { public static int X = Init("A.X", 1); static A() { Console.WriteLine("A cctor"); } static int Init(string s, int v) { Console.WriteLine(s); return v; } }
class B { public static int Y = Init(); static int Init() { Console.WriteLine("B.Y init, A.X=" + A.X); return 2; } }
