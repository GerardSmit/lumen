static async ValueTask<int> VT(bool sync) { if (!sync) await Task.Yield(); return 7; }
var a = VT(true);
Console.WriteLine(a.IsCompletedSuccessfully);
Console.WriteLine(await a);
var b = VT(false);
Console.WriteLine(await b);
Console.WriteLine(await new ValueTask<int>(3));
Console.WriteLine(await ValueTask.FromResult(4));
