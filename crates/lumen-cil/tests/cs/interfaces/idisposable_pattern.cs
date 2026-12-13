using (var r = new R()) { Console.WriteLine("work"); }
var r2 = new R(); r2.Dispose(); r2.Dispose();
await using (var ar = new AR()) { Console.WriteLine("async work"); }
class R : IDisposable { bool d; public void Dispose() { if (d) { Console.WriteLine("already"); return; } d = true; Console.WriteLine("disposed"); } }
class AR : IAsyncDisposable { public async ValueTask DisposeAsync() { await Task.Yield(); Console.WriteLine("async disposed"); } }
