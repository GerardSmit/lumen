IEnumerable<int> G(int n) { if (n < 0) throw new ArgumentException("neg"); for (int i = 0; i < n; i++) yield return i; }
try { var e = G(-1); Console.WriteLine("created"); e.GetEnumerator().MoveNext(); } catch (ArgumentException x) { Console.WriteLine("thrown late " + x.Message); }
var en = G(2).GetEnumerator();
Console.WriteLine(en.MoveNext() + " " + en.Current + " " + en.MoveNext() + " " + en.Current + " " + en.MoveNext() + " " + en.Current);
IEnumerable<int> Th() { yield return 1; throw new Exception("mid"); }
var got = new List<int>(); try { foreach (var x in Th()) got.Add(x); } catch (Exception x) { Console.WriteLine(string.Join(",", got) + " " + x.Message); }
IEnumerable<string> Nested() { foreach (var a in G(2)) foreach (var b in G(2)) yield return a + "" + b; }
Console.WriteLine(string.Join(",", Nested()));
IEnumerable<int> Inf() { int i = 0; while (true) yield return i++; }
Console.WriteLine(Inf().Skip(5).Take(3).Sum());
IEnumerable<int> Brk() { for (int i = 0; ; i++) { if (i > 3) yield break; yield return i; } }
Console.WriteLine(string.Join("", Brk()));
