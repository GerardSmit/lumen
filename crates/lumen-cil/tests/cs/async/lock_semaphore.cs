var sem = new SemaphoreSlim(1);
int shared = 0;
async Task Work() { await sem.WaitAsync(); try { int v = shared; await Task.Yield(); shared = v + 1; } finally { sem.Release(); } }
await Task.WhenAll(Enumerable.Range(0, 10).Select(_ => Work()));
Console.WriteLine(shared);
