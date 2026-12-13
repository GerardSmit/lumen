var p = new P();
p.A = 3; p.SetB(4);
Console.WriteLine(p.Sum + " " + p.Count);
p.Lazy = 10;
Console.WriteLine(p.Lazy);
Console.WriteLine(p.Init + " " + new P { Init = 9 }.Init);
Console.WriteLine(p[2] + " " + p["ab"]);
p[1] = 7;
Console.WriteLine(p[1]);
class P {
    int[] arr = new int[4];
    public int A { get; set; }
    public int B { get; private set; }
    public void SetB(int b) { B = b; }
    public int Sum => A + B;
    public int Count { get; } = 5;
    int lazy;
    public int Lazy { get => lazy * 2; set { lazy = value; } }
    public int Init { get; init; } = 1;
    public int this[int i] { get => arr[i]; set => arr[i] = value; }
    public string this[string s] => s + s.Length;
}
