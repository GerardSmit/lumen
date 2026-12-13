var tcs = new TaskCompletionSource<bool>();
async void Fire() { Console.WriteLine("void start"); await Task.Yield(); Console.WriteLine("void ran"); tcs.SetResult(true); }
Fire();
await tcs.Task;
Console.WriteLine("done");
