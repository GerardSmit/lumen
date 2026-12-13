var cts = new CancellationTokenSource();
async Task<int> Loop(CancellationToken ct) { int n = 0; while (true) { ct.ThrowIfCancellationRequested(); n++; await Task.Yield(); if (n == 5) cts.Cancel(); } }
try { await Loop(cts.Token); } catch (OperationCanceledException) { Console.WriteLine("cancelled, requested=" + cts.IsCancellationRequested); }
var reg = new CancellationTokenSource();
reg.Token.Register(() => Console.WriteLine("callback"));
reg.Cancel();
Console.WriteLine(reg.Token.IsCancellationRequested);
