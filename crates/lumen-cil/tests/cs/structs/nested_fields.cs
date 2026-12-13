var o = new Outer();
o.In.V = 5;
o.Arr[1].V = 6;
Console.WriteLine(o.In.V + " " + o.Arr[1].V);
var copy = o;
copy.In.V = 100;
copy.Arr[1].V = 200;
Console.WriteLine(o.In.V + " " + o.Arr[1].V);
struct Inner { public int V; }
struct Outer { public Inner In; public Inner[] Arr; public Outer() { Arr = new Inner[2]; } }
