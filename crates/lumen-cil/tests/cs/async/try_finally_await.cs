static async Task<int> F() {
    try { Console.WriteLine("try"); await Task.Yield(); Console.WriteLine("after yield"); return 1; }
    finally { Console.WriteLine("finally"); await Task.Yield(); Console.WriteLine("finally after yield"); }
}
Console.WriteLine(await F());
static async Task G() {
    try { await Task.Yield(); throw new Exception("e"); }
    catch (Exception e) { Console.WriteLine("catch " + e.Message); await Task.Yield(); Console.WriteLine("catch resumed"); }
}
await G();
