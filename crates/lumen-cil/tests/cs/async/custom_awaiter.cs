Console.WriteLine(await new Ready(5));
Console.WriteLine(await new Ready(6) + await new Ready(7));
async Task<int> F() { int a = await new Ready(1); int b = await new Ready(2); return a + b; }
Console.WriteLine(await F());
struct Ready(int v) { public ReadyAwaiter GetAwaiter() => new(v); }
struct ReadyAwaiter(int v) : System.Runtime.CompilerServices.INotifyCompletion { public bool IsCompleted => true; public int GetResult() => v; public void OnCompleted(Action a) => a(); }
