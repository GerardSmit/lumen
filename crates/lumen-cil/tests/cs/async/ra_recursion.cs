// features: runtime-async
static async Task<int> Sum(int n) { if (n == 0) return 0; if (n % 7 == 0) await Task.Yield(); return n + await Sum(n - 1); }
Console.WriteLine(await Sum(300));
static async Task<long> Fib(int n) => n < 2 ? n : await Fib(n - 1) + await Fib(n - 2);
Console.WriteLine(await Fib(15));
