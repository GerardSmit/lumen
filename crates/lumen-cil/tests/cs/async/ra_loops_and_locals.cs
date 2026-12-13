// features: runtime-async
static async Task<string> F(int n) {
    var parts = new List<string>(); int acc = 0;
    for (int i = 0; i < n; i++) { acc += i; await Task.Yield(); parts.Add($"{i}:{acc}"); }
    foreach (var p in parts.ToArray()) { await Task.Yield(); acc += p.Length; }
    return string.Join(",", parts) + " " + acc;
}
Console.WriteLine(await F(5));
var fs = new List<Func<Task<int>>>(); for (int i = 0; i < 3; i++) { int j = i; fs.Add(async () => { await Task.Yield(); return j * j; }); }
foreach (var f in fs) Console.Write(await f() + " "); Console.WriteLine();
