var tcs = new TaskCompletionSource<int>(TaskCreationOptions.RunContinuationsAsynchronously);
async Task<int> Waiter() { Console.WriteLine("waiting"); int v = await tcs.Task; Console.WriteLine("got " + v); return v * 2; }
var w = Waiter();
Console.WriteLine("completed=" + w.IsCompleted);
tcs.SetResult(21);
Console.WriteLine(await w);
var tcs2 = new TaskCompletionSource();
var w2 = Task.Run(async () => { await tcs2.Task; return 1; });
tcs2.SetResult();
Console.WriteLine(await w2);
