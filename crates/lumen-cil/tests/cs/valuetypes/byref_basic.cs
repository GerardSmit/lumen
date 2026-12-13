int x = 1;
Inc(ref x);
Inc(ref x);
Console.WriteLine(x);
Set(out int y);
Console.WriteLine(y);
int p = 3, q = 4;
Swap(ref p, ref q);
Console.WriteLine(p * 10 + q);
RefS() = 5;
RefS()++;
Console.WriteLine(S.V);
ref int r = ref x;
r = 100;
Console.WriteLine(x);
long l = 5;
ref long rl = ref l;
rl += 3;
Console.WriteLine(l);
double d = 1.5;
Twice(ref d);
Console.WriteLine(d);
string str = "a";
SetS(ref str);
Console.WriteLine(str);
byte bb = 250;
AddTen(ref bb);
Console.WriteLine(bb);
ref int rr = ref r;
rr += 1;
Console.WriteLine(x);
static ref int RefS() => ref S.V;
static void Inc(ref int x) { x++; }
static void Set(out int x) { x = 42; }
static void Swap(ref int a, ref int b) { int t = a; a = b; b = t; }
static void Twice(ref double d) { d *= 2; }
static void SetS(ref string s) { s = "changed"; }
static void AddTen(ref byte b) { b += 10; }
class S { public static int V; }