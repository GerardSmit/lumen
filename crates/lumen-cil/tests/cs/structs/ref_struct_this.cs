var c = new Counter();
c.Add(3); c.Add(4);
Console.WriteLine(c.Total);
var arr = new Counter[2];
arr[1].Add(9);
Console.WriteLine(arr[1].Total + " " + arr[0].Total);
Counter.Twice(ref c);
Console.WriteLine(c.Total);
struct Counter { public int Total; public void Add(int n) { Total += n; } public static void Twice(ref Counter c) { c.Add(c.Total); } }
