foreach (var n in new[] { -5, 0, 3, 15, 100 }) Console.Write(Cls(n) + " ");
Console.WriteLine();
static string Cls(int n) => n switch { < 0 => "neg", 0 => "zero", > 0 and < 10 => "small", >= 10 and < 100 => "mid", _ => "big" };
foreach (var c in "a1 !Z") Console.Write(Kind(c));
Console.WriteLine();
static string Kind(char c) => c switch { >= 'a' and <= 'z' => "l", >= 'A' and <= 'Z' => "U", >= '0' and <= '9' => "d", ' ' => "_", _ => "?" };
Console.WriteLine(Day(DayOfWeek.Saturday) + Day(DayOfWeek.Monday));
static string Day(DayOfWeek d) => d switch { DayOfWeek.Saturday or DayOfWeek.Sunday => "W", _ => "w" };
try { _ = Bad(5); } catch (InvalidOperationException) { Console.WriteLine("no match"); }
static int Bad(int x) => x switch { 1 => 1, _ when x > 10 => 2, _ => throw new InvalidOperationException() };
