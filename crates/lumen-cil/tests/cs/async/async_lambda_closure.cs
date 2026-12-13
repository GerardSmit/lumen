int total = 0;
Func<int, Task> add = async n => { await Task.Yield(); total += n; };
await add(3); await add(4);
Console.WriteLine(total);
var fs = new List<Func<Task<int>>>();
for (int i = 0; i < 3; i++) { int j = i; fs.Add(async () => { await Task.Yield(); return j * 10; }); }
foreach (var f in fs) Console.Write(await f() + " ");
Console.WriteLine();
Func<Task<string>> g = async () => "lam";
Console.WriteLine(await g());
