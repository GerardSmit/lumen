int[] a = { 1, 2, 3 };
ref int first = ref a[0];
first = 10;
Console.WriteLine(a[0]);
ref int Find(int[] arr, int v) { for (int i = 0; i < arr.Length; i++) if (arr[i] == v) return ref arr[i]; throw new Exception(); }
Find(a, 2) = 20;
Console.WriteLine(string.Join(",", a));
ref int r = ref Find(a, 3); r++; r += 10;
Console.WriteLine(a[2]);
var h = new Holder(); h.Ref() += 5; h.Ref()++;
Console.WriteLine(h.Value);
ref readonly int ro = ref h.RO(); Console.WriteLine(ro);
int x = 1; ref int rx = ref x; ref int ry = ref rx; ry = 9; Console.WriteLine(x);
rx = ref a[1]; rx = 77; Console.WriteLine(a[1] + " " + x);
Swap(ref a[0], ref a[2]); Console.WriteLine(string.Join(",", a));
static void Swap(ref int p, ref int q) { var t = p; p = q; q = t; }
class Holder { public int Value; public ref int Ref() => ref Value; public ref readonly int RO() => ref Value; }
