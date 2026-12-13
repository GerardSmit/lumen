var t = Task.Run(() => 6 * 7);
Console.WriteLine(await t);
var r = await Task.Run(async () => { await Task.Yield(); return "inner"; });
Console.WriteLine(r);
Console.WriteLine(Task.Run(() => 1).Result + Task.Run(() => 2).GetAwaiter().GetResult());
var ts = Enumerable.Range(1, 4).Select(i => Task.Run(() => i * i)).ToList();
Console.WriteLine(string.Join(",", await Task.WhenAll(ts)));
