var l = new LinkedList<int>();
l.AddLast(2); l.AddFirst(1); var n3 = l.AddLast(3); l.AddAfter(l.First!, 99);
Console.WriteLine(string.Join(",", l) + " " + l.Count);
l.Remove(99); l.Remove(n3);
Console.WriteLine(string.Join(",", l) + " " + l.First!.Value + " " + l.Last!.Value);
l.AddBefore(l.Last, 7);
Console.WriteLine(string.Join(",", l) + " " + l.Contains(7) + " " + l.Find(2)!.Previous!.Value);
l.RemoveFirst(); l.RemoveLast();
Console.WriteLine(string.Join(",", l));
