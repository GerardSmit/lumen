// features: runtime-async
static async Task<int> F(int x) { return x + 1; }
static async Task<int> G(int x) { int r = await F(x); await Task.Yield(); return r * 2; }
Console.WriteLine(await F(1));
Console.WriteLine(await G(3));
Console.WriteLine(await Task.WhenAll(G(1), G(2), G(3)).ContinueWith(t => t.Result.Sum()));
