static async Task<string> Work(string n) {
    Console.WriteLine(n + " start");
    await Task.Yield();
    Console.WriteLine(n + " resumed");
    await Task.Yield();
    Console.WriteLine(n + " done");
    return n;
}
Console.WriteLine(await Work("a"));
var gate = new TaskCompletionSource();
async Task<string> Gated() { Console.WriteLine("g start"); await gate.Task; Console.WriteLine("g resumed"); await Task.Yield(); Console.WriteLine("g done"); return "g"; }
var t = Gated();
Console.WriteLine("after call, completed=" + t.IsCompleted);
gate.SetResult();
Console.WriteLine(await t);
Console.WriteLine("end");
