var order = new List<int>();
var gate = new TaskCompletionSource();
async Task A() { order.Add(1); await gate.Task; order.Add(3); await Task.Yield(); order.Add(4); }
var t = A();
order.Add(2);
gate.SetResult();
await t;
order.Add(5);
Console.WriteLine(string.Join(",", order));
