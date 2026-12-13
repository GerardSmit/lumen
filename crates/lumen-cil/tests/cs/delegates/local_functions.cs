int total = 0;
void Add(int n) { total += n; }
Add(3); Add(4);
Console.WriteLine(total);
Console.WriteLine(Fib(15));
static int Fib(int n) { return F(n); int F(int k) => k < 2 ? k : F(k - 1) + F(k - 2); }
IEnumerable<int> Gen() { yield return Helper(1); yield return Helper(2); int Helper(int x) => x * total; }
Console.WriteLine(string.Join(",", Gen()));
Func<int> f = Local; Console.WriteLine(f());
int Local() => total * 2;
static void Rec(int n) { if (n == 0) return; Console.Write(n); Rec(n - 1); }
Rec(5); Console.WriteLine();
