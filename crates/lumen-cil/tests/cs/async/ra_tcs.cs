// features: runtime-async
var tcs = new TaskCompletionSource<int>();
async Task<int> W() { Console.WriteLine("wait"); var v = await tcs.Task; Console.WriteLine("got " + v); return v + 1; }
var t = W();
Console.WriteLine("completed=" + t.IsCompleted);
tcs.SetResult(5);
Console.WriteLine(await t);
