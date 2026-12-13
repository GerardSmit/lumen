var m = new int[3, 4];
for (int i = 0; i < 3; i++) for (int j = 0; j < 4; j++) m[i, j] = i * 10 + j;
Console.WriteLine(m[2, 3] + " " + m.GetLength(0) + " " + m.GetLength(1) + " " + m.Rank + " " + m.Length);
int s = 0; foreach (var x in m) s += x; Console.WriteLine(s);
var j2 = new int[3][]; for (int i = 0; i < 3; i++) { j2[i] = new int[i + 1]; for (int k = 0; k <= i; k++) j2[i][k] = k; }
Console.WriteLine(string.Join("|", j2.Select(r => string.Join(",", r))));
var c3 = new int[2, 2, 2]; c3[1, 1, 1] = 5; Console.WriteLine(c3.Cast<int>().Sum() + " " + c3.Rank);
var lb = Array.CreateInstance(typeof(int), new[] { 3 }, new[] { 2 }); lb.SetValue(7, 2); Console.WriteLine(lb.GetValue(2) + " " + lb.GetLowerBound(0) + " " + lb.GetUpperBound(0));
var sq = new string[2, 2] { { "a", "b" }, { "c", "d" } }; Console.WriteLine(sq[1, 0] + sq[0, 1]);
Console.WriteLine(new int[0].Length + " " + new int[0, 5].Length + " " + new int[2][].Length + " " + (new int[2][][])[1]);
