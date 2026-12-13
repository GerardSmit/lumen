static string F(object o) { switch (o) { case int i when i > 10: return "big"; case int i: return "int" + i; case string s: return "str"; case null: return "null"; default: return "other"; } }
Console.WriteLine(F(50) + F(5) + F("x") + F(null) + F(1.5));
int n = 3; switch (n) { case 1: case 2: Console.WriteLine("low"); break; case 3: Console.WriteLine("three"); goto case 4; case 4: Console.WriteLine("four"); break; default: Console.WriteLine("d"); break; }
switch ("b") { case "a": Console.WriteLine("A"); break; case "b": { Console.WriteLine("B"); break; } }
var r = 0; for (int i = 0; i < 10; i++) { switch (i % 3) { case 0: continue; case 1: r += i; break; default: r += 100; break; } } Console.WriteLine(r);
