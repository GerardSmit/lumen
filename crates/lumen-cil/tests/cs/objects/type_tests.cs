object[] os = { 1, "s", 2.5, null, new int[2], new List<int>(), 'c', 5L, new Exception("e") };
foreach (var o in os) {
    string r = o switch { null => "null", int => "int", string => "string", double => "double", int[] => "int[]", System.Collections.IList => "IList", char => "char", Exception => "exception", _ => "other" };
    Console.WriteLine(r);
}
object x = "hello";
Console.WriteLine(x is string s && s.Length == 5);
Console.WriteLine(x as int?);
Console.WriteLine(x is IComparable);
Console.WriteLine(x.GetType() == typeof(string));
Console.WriteLine(typeof(List<int>).Name + " " + typeof(int[]).Name + " " + typeof(Dictionary<string,int>).Name);
