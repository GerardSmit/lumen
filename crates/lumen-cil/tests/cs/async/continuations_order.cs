var log = new List<string>();
var tcs = new TaskCompletionSource<int>();
var t1 = tcs.Task.ContinueWith(t => log.Add("c1 " + t.Result), TaskContinuationOptions.ExecuteSynchronously);
var t2 = tcs.Task.ContinueWith(t => log.Add("c2 " + t.Result), TaskContinuationOptions.ExecuteSynchronously);
log.Add("before set");
tcs.SetResult(1);
await Task.WhenAll(t1, t2);
log.Sort(StringComparer.Ordinal);
Console.WriteLine(string.Join("|", log));
