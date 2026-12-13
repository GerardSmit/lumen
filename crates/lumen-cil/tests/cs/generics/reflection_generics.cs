var lt = typeof(List<int>);
Console.WriteLine(lt.IsGenericType + " " + typeof(List<>).IsGenericTypeDefinition + " " + typeof(int).IsGenericType + " " + lt.IsConstructedGenericType);
Console.WriteLine(lt.Name + " " + lt);
Console.WriteLine(typeof(Dictionary<string, List<int>>).GetGenericArguments()[1]);
Console.WriteLine(typeof(Dictionary<string, int>).GetGenericTypeDefinition());
Console.WriteLine(typeof(Func<int, string>).FullName!.StartsWith("System.Func`2[[System.Int32, System.Private.CoreLib, Version=") + " " + typeof(Func<int, string>).Name);
var made = typeof(List<>).MakeGenericType(typeof(string));
Console.WriteLine(made + " " + (typeof(List<>).MakeGenericType(typeof(int)) == lt));
var o = Activator.CreateInstance(typeof(List<>).MakeGenericType(typeof(int)));
Console.WriteLine(o!.GetType() + " " + ((List<int>)o).Count);
Console.WriteLine(typeof(List<int>[]).Name + " " + typeof(int[]).FullName);

Console.WriteLine(EqualityComparer<int>.Default.Equals(3, 3) + " " + EqualityComparer<string>.Default.Equals("a", "b"));
Console.WriteLine(EqualityComparer<P>.Default.Equals(new P(1), new P(1)) + " " + EqualityComparer<int?>.Default.Equals(null, null) + " " + EqualityComparer<Color>.Default.Equals(Color.Red, Color.Blue));
Console.WriteLine(Comparer<int>.Default.Compare(1, 2) + " " + Comparer<string>.Default.Compare("b", "a") + " " + Comparer<Color>.Default.Compare(Color.Blue, Color.Blue));
Console.WriteLine(Color.Green + " " + Enum.IsDefined(typeof(Color), 2) + " " + (Flags.A | Flags.C) + " " + string.Join(",", Enum.GetNames(typeof(Color))));
var arr = new[] { 3, 1, 2 };
Array.Sort(arr, Comparer<int>.Default);
Console.WriteLine(string.Join(",", arr));
IComparer<int> ic = Comparer<int>.Default;
Comparison<int> cmp = ic.Compare;
Console.WriteLine(cmp(3, 1) + " " + cmp(1, 3));
var src = new[] { "b", "a" };
var dst = new string[3];
Array.Copy(src, dst, 2);
Console.WriteLine(string.Join(",", dst.Select(s => s ?? "null")));

record struct P(int X);
enum Color { Red, Blue, Green }
[Flags] enum Flags { A = 1, B = 2, C = 4 }
