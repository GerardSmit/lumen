using System;

var arr = new V3[4];
for (int i = 0; i < arr.Length; i++) arr[i] = new V3(i, i * 2, i * 3);
float total = 0;
for (int i = 0; i < arr.Length; i++) total += arr[i].Sum();
Console.WriteLine((int)total);

arr[2].X = 100;
Console.WriteLine((int)arr[2].X);
ref V3 r = ref arr[3];
r.Y = 5;
Console.WriteLine((int)arr[3].Y);
V3 copy = arr[1];
copy.X = 77;
Console.WriteLine((int)arr[1].X);

V3 acc = default;
for (int i = 0; i < 50; i++) acc = Add(acc, new V3(1, 2, 3));
Console.WriteLine((int)acc.Z);

var h = new Holder();
h.Pos = new V3(1, 2, 3);
h.Pos.X += 10;
Console.WriteLine((int)h.Pos.X);
Console.WriteLine((int)h.Get().Z);
Holder.Origin = new V3(4, 5, 6);
Console.WriteLine((int)Holder.Origin.Y);
Holder.Origin.Y = 50;
Console.WriteLine((int)(Holder.Origin.Y + Holder.Origin.X));

object boxed = acc;
V3 back = (V3)boxed;
Console.WriteLine((int)back.X);
back.X = 1;
Console.WriteLine((int)((V3)boxed).X);
Console.WriteLine(boxed is V3);
Console.WriteLine(boxed.ToString());

var tagged = new Tagged { Name = "n", Pos = new V3(7, 8, 9) };
var tagged2 = tagged;
tagged2.Name = "m";
Console.WriteLine(tagged.Name + tagged2.Name);
Tagged[] ts = new Tagged[2];
ts[1] = tagged2;
Console.WriteLine(ts[1].Name + ts[0].Name);
Console.WriteLine(Pass(tagged).Name);

int[,] grid = new int[2, 2];
ref int cell = ref grid[1, 1];
cell = 9;
Console.WriteLine(grid[1, 1]);
P2[,] pg = new P2[2, 2];
pg[1, 0] = new P2 { A = 3, B = 4 };
Console.WriteLine(pg[1, 0].A + pg[1, 0].B + pg[0, 0].A);

static V3 Add(V3 a, V3 b) => new V3(a.X + b.X, a.Y + b.Y, a.Z + b.Z);
static Tagged Pass(Tagged t) { t.Name = t.Name + "!"; return t; }
struct V3
{
    public float X, Y, Z;
    public V3(float x, float y, float z) { X = x; Y = y; Z = z; }
    public float Sum() => X + Y + Z;
    public override string ToString() => "V3";
}
struct P2 { public int A, B; }
struct Tagged { public string Name; public V3 Pos; }
class Holder
{
    public V3 Pos;
    public static V3 Origin;
    public V3 Get() => new V3(Pos.X, Pos.Y, Pos.Z);
}
