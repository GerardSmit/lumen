Counter.Reset();
var a = new Counter(); var b = new Counter();
a.Inc(); a.Inc(); b.Inc();
Console.WriteLine(a.Local + " " + b.Local + " " + Counter.Total);
Console.WriteLine(Counter.Created);
class Counter {
    public static int Total; public static int Created;
    public int Local;
    public Counter() { Created++; }
    public void Inc() { Local++; Total++; }
    public static void Reset() { Total = 0; Created = 0; }
}
