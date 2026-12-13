var d = new Dictionary<int, S>(); d[1] = new S { V = 1 };
var c = d[1]; c.V = 5; Console.WriteLine(d[1].V);
d[1] = c; Console.WriteLine(d[1].V);
var l = new List<S> { new() { V = 1 } }; l[0] = l[0] with { V = 9 }; Console.WriteLine(l[0].V);
var s = new Stack<S>(); s.Push(new S { V = 3 }); Console.WriteLine(s.Peek().V + s.Pop().V);
S[] arr = new S[2]; ref S r = ref arr[1]; r.V = 4; Console.WriteLine(arr[1].V);
var q = new Queue<(int a, S s)>(); q.Enqueue((1, new S { V = 2 })); Console.WriteLine(q.Dequeue().s.V);
var set = new HashSet<S> { new S { V = 1 }, new S { V = 1 } }; Console.WriteLine(set.Count);
Console.WriteLine(Comparer<S>.Default.Compare(new S { V = 1 }, new S { V = 2 }));
record struct S : IComparable<S> { public int V { get; set; } public int CompareTo(S o) => V.CompareTo(o.V); }
