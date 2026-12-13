long sum = 0; var a = new int[100000];
for (int i = 0; i < a.Length; i++) a[i] = i ^ (i >> 3);
for (int r = 0; r < 20; r++) for (int i = 0; i < a.Length; i++) sum += a[i] & 0xFF;
Console.WriteLine(sum);
var m = new long[50, 50]; for (int i = 0; i < 50; i++) for (int j = 0; j < 50; j++) m[i, j] = i * j;
long t = 0; for (int i = 0; i < 50; i++) for (int j = 0; j < 50; j++) t += m[i, j] * m[j, i]; Console.WriteLine(t);
var dp = new long[91]; dp[1] = 1; for (int i = 2; i <= 90; i++) dp[i] = dp[i - 1] + dp[i - 2]; Console.WriteLine(dp[90]);
var c = new byte[256]; foreach (var ch in "the quick brown fox jumps over the lazy dog") c[ch]++; Console.WriteLine(c[' '] + " " + c['o'] + " " + c['e']);
