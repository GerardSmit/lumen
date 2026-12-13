static void Bubble(int[] a) { for (int i = 0; i < a.Length; i++) for (int j = 0; j + 1 < a.Length - i; j++) if (a[j] > a[j + 1]) (a[j], a[j + 1]) = (a[j + 1], a[j]); }
static int[] Sieve(int n) { var s = new bool[n + 1]; var r = new List<int>(); for (int i = 2; i <= n; i++) { if (s[i]) continue; r.Add(i); for (int j = i * i; j <= n; j += i) s[j] = true; } return r.ToArray(); }
static int Bin(int[] a, int v) { int lo = 0, hi = a.Length - 1; while (lo <= hi) { int m = (lo + hi) / 2; if (a[m] == v) return m; if (a[m] < v) lo = m + 1; else hi = m - 1; } return -1; }
static void Quick(int[] a, int lo, int hi) { if (lo >= hi) return; int p = a[(lo + hi) / 2], i = lo, j = hi; while (i <= j) { while (a[i] < p) i++; while (a[j] > p) j--; if (i <= j) { (a[i], a[j]) = (a[j], a[i]); i++; j--; } } Quick(a, lo, j); Quick(a, i, hi); }
var a = new[] { 9, 4, 7, 1, 8, 2, 6, 3, 5, 0 }; var b = (int[])a.Clone();
Bubble(a); Quick(b, 0, b.Length - 1);
Console.WriteLine(string.Join("", a) + " " + a.SequenceEqual(b) + " " + Bin(a, 7) + " " + Bin(a, 11));
Console.WriteLine(string.Join(",", Sieve(60)));
var rng = 12345u; var big = new int[1000]; for (int i = 0; i < big.Length; i++) { rng = rng * 1664525u + 1013904223u; big[i] = (int)(rng >> 16) % 1000; }
Quick(big, 0, big.Length - 1); Console.WriteLine(big[0] + " " + big[500] + " " + big[999] + " " + (Enumerable.Range(1, 999).All(i => big[i - 1] <= big[i])));
var mat = new double[3, 3]; for (int i = 0; i < 3; i++) for (int j = 0; j < 3; j++) mat[i, j] = i == j ? 2 : 1;
double det = mat[0, 0] * (mat[1, 1] * mat[2, 2] - mat[1, 2] * mat[2, 1]) - mat[0, 1] * (mat[1, 0] * mat[2, 2] - mat[1, 2] * mat[2, 0]) + mat[0, 2] * (mat[1, 0] * mat[2, 1] - mat[1, 1] * mat[2, 0]);
Console.WriteLine(det);
