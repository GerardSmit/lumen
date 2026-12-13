using (var r = new Res("a")) { Console.WriteLine("body"); }
Console.WriteLine("after");
try { using var r2 = new Res("b"); throw new Exception("boom"); } catch (Exception e) { Console.WriteLine(e.Message); }
using (var x = new Res("c")) using (var y = new Res("d")) { Console.WriteLine("nested"); }
class Res(string n) : IDisposable { public void Dispose() => Console.WriteLine("dispose " + n); }
