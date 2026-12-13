S? a = null; S? b = new S { V = 2 };
Console.WriteLine(a.HasValue + " " + b.HasValue + " " + b.Value.V + " " + b?.V + " " + a?.V + " " + (a?.V ?? -1));
S c = a ?? new S { V = 7 }; Console.WriteLine(c.V);
b = b.Value with { V = 3 }; Console.WriteLine(b!.Value.V);
Console.WriteLine(a == null ? "null" : "not");
Console.WriteLine((a, b).Equals((null, new S { V = 3 })));
(int, int)? t = (1, 2); Console.WriteLine(t?.Item2);
int? x = 5; double? y = x; long? z = x + 1; Console.WriteLine(y + " " + z + " " + (x == 5L));
bool? flag = null; Console.WriteLine((flag == true) + " " + (flag == false) + " " + (flag & false) + " " + (flag | true) + " " + (flag ^ true));
record struct S { public int V; }
