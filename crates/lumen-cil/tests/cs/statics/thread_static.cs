TS.V = 5;
int seen = -1;
var t = new Thread(() => { seen = TS.V; TS.V = 9; });
t.Start(); t.Join();
Console.WriteLine(TS.V + " " + seen);
var local = new ThreadLocal<int>(() => 7);
local.Value = 8;
int other = 0;
var t2 = new Thread(() => other = local.Value); t2.Start(); t2.Join();
Console.WriteLine(local.Value + " " + other);
class TS { [ThreadStatic] public static int V; }
