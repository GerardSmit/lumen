static int Get(int[]? a) => a?.Length ?? throw new ArgumentNullException(nameof(a));
try { Get(null); } catch (ArgumentNullException e) { Console.WriteLine(e.ParamName); }
Console.WriteLine(Get(new int[3]));
string s = "x";
try { int v = s.Length > 5 ? 1 : throw new InvalidOperationException("short"); } catch (InvalidOperationException e) { Console.WriteLine(e.Message); }
