static async Task<int> Delay(int v) { await Task.Yield(); return v; }
var rs = await Task.WhenAll(Delay(1), Delay(2), Delay(3));
Console.WriteLine(string.Join(",", rs));
var first = await Task.WhenAny(Task.FromResult(5), new TaskCompletionSource<int>().Task);
Console.WriteLine(first.Result);
await Task.WhenAll(new List<Task> { Delay(1), Delay(2) });
Console.WriteLine("all done");
var tasks = Enumerable.Range(0, 5).Select(i => Delay(i * i)).ToArray();
Console.WriteLine((await Task.WhenAll(tasks)).Sum());
