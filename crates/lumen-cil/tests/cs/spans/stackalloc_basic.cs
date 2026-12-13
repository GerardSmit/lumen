Span<int> s = stackalloc int[5];
for (int i = 0; i < s.Length; i++) s[i] = i * i;
Console.WriteLine(string.Join(",", s.ToArray()) + " " + s.Length);
Span<byte> b = stackalloc byte[4] { 1, 2, 3, 4 };
Console.WriteLine(b[0] + b[3]);
int total = 0; foreach (var x in s) total += x;
Console.WriteLine(total);
Console.WriteLine(Sum(stackalloc int[] { 1, 2, 3 }));
unsafe { int* p = stackalloc int[3]; p[0] = 7; p[2] = 9; Console.WriteLine(p[0] + p[1] + p[2]); }
static int Sum(ReadOnlySpan<int> s) { int t = 0; foreach (var x in s) t += x; return t; }
