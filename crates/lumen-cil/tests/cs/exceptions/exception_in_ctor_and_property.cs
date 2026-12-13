try { new Bad(1); } catch (Exception e) { Console.WriteLine(e.Message); }
try { _ = new Bad(0).V; } catch (Exception e) { Console.WriteLine(e.Message); }
var ok = new Bad(2); Console.WriteLine(ok.V);
try { ok.V = -1; } catch (ArgumentOutOfRangeException e) { Console.WriteLine(e.ParamName); }
class Bad { int v; public Bad(int n) { if (n == 1) throw new InvalidOperationException("ctor fail"); v = n; } public int V { get { if (v == 0) throw new InvalidOperationException("getter fail"); return v; } set { if (value < 0) throw new ArgumentOutOfRangeException(nameof(value)); v = value; } } }
