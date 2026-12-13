static async Task<int> F(int x) { return x + 1; }
static async Task<int> G(int x) { int r = await F(x); return r * 2; }
Console.WriteLine(await F(1));
Console.WriteLine(await G(3));
var t = F(5);
Console.WriteLine(t.IsCompleted + " " + t.Result);
await Task.CompletedTask;
Console.WriteLine(await Task.FromResult("fr"));
