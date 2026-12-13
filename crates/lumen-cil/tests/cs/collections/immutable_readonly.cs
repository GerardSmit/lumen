var l = new List<int> { 1, 2, 3 };
IReadOnlyList<int> ro = l;
var wrapped = l.AsReadOnly();
l.Add(4);
Console.WriteLine(ro.Count + " " + wrapped.Count + " " + ro[3]);
try { ((IList<int>)wrapped).Add(5); } catch (NotSupportedException) { Console.WriteLine("NSE"); }
var arr = new[] { 1, 2 };
IList<int> il = arr;
try { il.Add(3); } catch (NotSupportedException) { Console.WriteLine("array fixed"); }
var im = System.Collections.Immutable.ImmutableList.Create(1, 2, 3);
var im2 = im.Add(4);
Console.WriteLine(im.Count + " " + im2.Count);
var fd = System.Collections.Frozen.FrozenSet.ToFrozenSet(new[] { 3, 1, 2 });
Console.WriteLine(fd.Contains(2) + " " + fd.Count);
