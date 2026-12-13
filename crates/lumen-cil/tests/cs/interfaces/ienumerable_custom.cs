var r = new Range3(2, 5);
foreach (var x in r) Console.Write(x + " ");
Console.WriteLine();
Console.WriteLine(r.Sum() + " " + r.Count());
var e = ((IEnumerable<int>)r).GetEnumerator();
e.MoveNext(); Console.WriteLine(e.Current);
class Range3(int a, int b) : IEnumerable<int> {
  public IEnumerator<int> GetEnumerator() { for (int i = a; i < b; i++) yield return i; }
  System.Collections.IEnumerator System.Collections.IEnumerable.GetEnumerator() => GetEnumerator();
}
