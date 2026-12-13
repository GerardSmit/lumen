using System.Runtime.InteropServices;
using System.Runtime.CompilerServices;
var list = new List<(string, int)>();
for (int i = 0; i < 20; i++) list.Add(("s" + i, i));
list.RemoveAt(3);
list.Insert(0, ("first", -1));
list.RemoveRange(5, 4);
Console.WriteLine(list.Count + " " + list[0].Item1 + " " + list[4].Item1 + " " + list[5].Item2);
var d = new Dictionary<string, int>();
for (int i = 0; i < 40; i++) d["k" + i] = i;
for (int i = 0; i < 40; i += 3) d.Remove("k" + i);
for (int i = 0; i < 10; i++) d["n" + i] = i;
int sum = 0;
foreach (var kv in d) sum += kv.Value;
Console.WriteLine(d.Count + " " + sum);
var arr = new (string, long, string)[] { ("a", 1, "x"), ("b", 2, "y"), ("c", 3, "z"), ("d", 4, "w") };
arr.AsSpan(0, 3).CopyTo(arr.AsSpan(1));
Console.WriteLine(arr[1].Item1 + arr[2].Item1 + arr[3].Item1 + arr[3].Item3);
Array.Copy(arr, 1, arr, 0, 3);
Console.WriteLine(arr[0].Item1 + arr[0].Item2 + arr[0].Item3);
Console.WriteLine(Pick(new string[] { "p", "q", "r" }));
Console.WriteLine(Pin());

static string Pick(string[] src)
{
    ref string r = ref MemoryMarshal.GetArrayDataReference(new string[] { "p" + src.Length, "q", "r" });
    var junk = new string[64];
    for (int i = 0; i < junk.Length; i++) junk[i] = "j" + i;
    return r + Unsafe.Add(ref r, 1) + Unsafe.Add(ref r, 2);
}

static string Pin()
{
    Span<(string, int)> s = new (string, int)[] { ("u", 1), ("v" + "k".Length, 2) };
    var junk = new string[64];
    for (int i = 0; i < junk.Length; i++) junk[i] = "j" + i;
    var t = new string[] { "m" + s.Length, "n" };
    return s[0].Item1 + s[1].Item1 + t[0];
}
