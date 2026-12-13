var s = new Stack2<int>(); s.Push(1); s.Push(2); s.Push(3);
Console.WriteLine(s.Pop() + " " + s.Count);
var t = new Stack2<string>(); t.Push("a"); t.Push("b");
Console.WriteLine(t.Pop() + t.Pop());
try { t.Pop(); } catch (InvalidOperationException e) { Console.WriteLine(e.Message); }
var pair = new Pair<int, string>(1, "x");
Console.WriteLine(pair.Swap());
class Stack2<T> { T[] a = new T[2]; int n; public int Count => n;
    public void Push(T v) { if (n == a.Length) Array.Resize(ref a, n * 2); a[n++] = v; }
    public T Pop() { if (n == 0) throw new InvalidOperationException("empty"); var v = a[--n]; a[n] = default!; return v; } }
class Pair<A, B>(A a, B b) { public Pair<B, A> Swap() => new(b, a); public override string ToString() => $"<{a},{b}>"; }
