using System; using System.Collections.Generic;
int a = 3, b = 3; long c = 5, d = 6; var e1 = Color.Red; var e2 = Color.Blue; char x = 'a', y = 'a'; bool p = true, q = false;
Console.WriteLine(EqualityComparer<int>.Default.Equals(a, b) + " " + EqualityComparer<int>.Default.Equals(a, 4) + " " + EqualityComparer<long>.Default.Equals(c, d) + " " + EqualityComparer<Color>.Default.Equals(e1, e2) + " " + EqualityComparer<char>.Default.Equals(x, y) + " " + EqualityComparer<bool>.Default.Equals(p, q) + " " + EqualityComparer<byte>.Default.Equals((byte)200, (byte)200));
var cmp = EqualityComparer<int>.Default;
Console.WriteLine(cmp.Equals(1, 1) + " " + EqualityComparer<double>.Default.Equals(double.NaN, double.NaN) + " " + EqualityComparer<string>.Default.Equals("a", "a"));
int n = 0; for (int i = 0; i < 100000; i++) if (EqualityComparer<int>.Default.Equals(i, n)) n++;
Console.WriteLine(n);
enum Color { Red, Blue }
