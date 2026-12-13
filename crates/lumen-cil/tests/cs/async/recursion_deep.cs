static async Task<int> Sum(int n) { if (n == 0) return 0; return n + await Sum(n - 1); }
Console.WriteLine(await Sum(500));
static async Task<int> Fib(int n) { if (n < 2) return n; var a = await Fib(n - 1); var b = await Fib(n - 2); return a + b; }
Console.WriteLine(await Fib(15));
