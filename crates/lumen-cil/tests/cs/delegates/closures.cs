var fs = new List<Func<int>>();
for (int i = 0; i < 3; i++) fs.Add(() => i);
Console.WriteLine(string.Join(",", fs.Select(f => f())));
var gs = new List<Func<int>>();
foreach (var i in new[] { 10, 20, 30 }) gs.Add(() => i);
Console.WriteLine(string.Join(",", gs.Select(f => f())));
var hs = new List<Func<int>>();
for (int i = 0; i < 3; i++) { int j = i; hs.Add(() => j * 2); }
Console.WriteLine(string.Join(",", hs.Select(f => f())));
int counter = 0;
Action inc = () => counter++;
inc(); inc(); inc();
Console.WriteLine(counter);
var mk = MakeCounter();
Console.WriteLine(mk() + " " + mk() + " " + mk());
var mk2 = MakeCounter();
Console.WriteLine(mk2());
static Func<int> MakeCounter() { int c = 0; return () => ++c; }
