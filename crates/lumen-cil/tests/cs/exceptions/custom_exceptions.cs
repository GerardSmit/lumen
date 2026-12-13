try { throw new AppEx("bad", 42); } catch (AppEx e) { Console.WriteLine($"{e.Message} {e.Code} {e is Exception}"); }
try { throw new SubEx(); } catch (AppEx e) { Console.WriteLine("base catch " + e.GetType().Name + " " + e.Message + " " + e.Code); }
var ex = new AppEx("m", 1, new Exception("inner"));
Console.WriteLine(ex.InnerException!.Message);
Console.WriteLine(ex.Data.Count);
ex.Data["k"] = "v";
Console.WriteLine(ex.Data["k"]);
class AppEx : Exception { public int Code; public AppEx(string m, int c, Exception? inner = null) : base(m, inner) { Code = c; } }
class SubEx : AppEx { public SubEx() : base("sub", 7) { } }
