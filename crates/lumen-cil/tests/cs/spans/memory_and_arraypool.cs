var m = new Memory<int>(new[] { 1, 2, 3, 4 });
var sl = m.Slice(1, 2);
sl.Span[0] = 20;
Console.WriteLine(string.Join(",", m.ToArray()) + " " + sl.Length);
ReadOnlyMemory<char> rm = "hello".AsMemory(1, 3);
Console.WriteLine(rm.ToString() + " " + rm.Span[0]);
var pool = System.Buffers.ArrayPool<byte>.Shared;
var buf = pool.Rent(10);
Console.WriteLine(buf.Length >= 10);
pool.Return(buf);
Console.WriteLine(await Sum(m));
var seg = new ArraySegment<int>(new[] { 1, 2, 3, 4, 5 }, 1, 3);
Console.WriteLine(seg.Count + " " + seg[0] + " " + string.Join(",", seg));
static async Task<int> Sum(Memory<int> m) { await Task.Yield(); int t = 0; foreach (var x in m.Span) t += x; return t; }
