var q = new Queue<int>(); q.Enqueue(1); q.Enqueue(2); q.Enqueue(3);
Console.WriteLine(q.Dequeue() + " " + q.Peek() + " " + q.Count + " " + string.Join(",", q));
var s = new Stack<string>(); s.Push("a"); s.Push("b"); s.Push("c");
Console.WriteLine(s.Pop() + " " + s.Peek() + " " + s.Count + " " + string.Join(",", s));
Console.WriteLine(q.TryDequeue(out var x) + " " + x + " " + q.TryPeek(out var y) + " " + y);
q.Clear(); Console.WriteLine(q.TryDequeue(out var z) + " " + z);
try { q.Dequeue(); } catch (InvalidOperationException) { Console.WriteLine("empty q"); }
try { new Stack<int>().Pop(); } catch (InvalidOperationException) { Console.WriteLine("empty s"); }
var big = new Queue<int>(); for (int i = 0; i < 100; i++) { big.Enqueue(i); if (i % 3 == 0) big.Dequeue(); }
Console.WriteLine(big.Count + " " + big.Peek() + " " + string.Join(",", big.ToArray().Take(4)));
var pq = new PriorityQueue<string, int>(); pq.Enqueue("c", 3); pq.Enqueue("a", 1); pq.Enqueue("b", 2);
while (pq.TryDequeue(out var el, out var pr)) Console.Write(el + pr + " ");
Console.WriteLine();
