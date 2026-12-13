static int Depth(int n) { if (n == 0) throw new Exception("bottom"); try { return Depth(n - 1); } finally { if (n % 25 == 0) Console.WriteLine("unwind " + n); } }
try { Depth(100); } catch (Exception e) { Console.WriteLine(e.Message); }
static int Sum(int n) => n == 0 ? 0 : n + Sum(n - 1);
Console.WriteLine(Sum(1000));
