void T(Action a) { try { a(); } catch (Exception e) { Console.WriteLine(e.GetType().Name); } }
int zero = 0;
T(() => Console.WriteLine(1 / zero));
T(() => Console.WriteLine(1 % zero));
T(() => Console.WriteLine(1L / zero));
T(() => { int[] a = new int[1]; a[1] = 0; });
T(() => { string s = null!; _ = s.Length; });
T(() => { object o = "x"; _ = (int)o; });
T(() => { _ = new int[-1 + zero]; });
T(() => { checked { int m = int.MaxValue; m += 1 + zero; } });
T(() => { _ = int.Parse("zz"); });
T(() => { _ = new List<int>()[0]; });
T(() => { _ = new Dictionary<int, int>()[1]; });
T(() => { _ = int.MinValue / (-1 + zero); });
T(() => { throw new NotImplementedException(); });
T(() => { _ = "abc".Substring(5); });
T(() => { _ = Enumerable.Empty<int>().First(); });
T(() => { var l = new List<int> { 1 }; foreach (var x in l) l.Add(1); });
T(() => { _ = (uint)(-1 - zero) / (uint)zero; });
