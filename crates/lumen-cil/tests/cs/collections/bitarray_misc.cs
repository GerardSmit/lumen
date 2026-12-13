var b = new System.Collections.BitArray(10);
b[1] = true; b[9] = true; b.Set(4, true);
int c = 0; foreach (bool x in b) if (x) c++;
Console.WriteLine(c + " " + b.Length + " " + b[4]);
b.Not(); c = 0; foreach (bool x in b) if (x) c++; Console.WriteLine(c);
Console.WriteLine(System.Numerics.BitOperations.PopCount(255u) + " " + System.Numerics.BitOperations.LeadingZeroCount(1u) + " " + System.Numerics.BitOperations.TrailingZeroCount(8u) + " " + System.Numerics.BitOperations.RotateLeft(0x80000001u, 1));
var kv = KeyValuePair.Create("k", 1); Console.WriteLine(kv);
var lk = new[] { "a1", "b1", "a2" }.ToLookup(s => s[0]);
Console.WriteLine(lk['a'].Count() + " " + lk.Count + " " + lk['z'].Count());
