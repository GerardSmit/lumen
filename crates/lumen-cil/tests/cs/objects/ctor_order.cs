var d = new Derived(5);
Console.WriteLine(d.X + " " + d.Y);
class Base {
    public int X = Log("Base field", 1);
    public Base(int v) { Log("Base ctor", v); Init(); }
    public virtual void Init() => Log("Base.Init", 0);
    protected static int Log(string s, int v) { Console.WriteLine(s + " " + v); return v; }
}
class Derived : Base {
    public int Y = Log("Derived field", 2);
    public Derived(int v) : base(v + 1) { Log("Derived ctor", v); }
    public override void Init() => Log("Derived.Init Y=" + Y, 0);
}
