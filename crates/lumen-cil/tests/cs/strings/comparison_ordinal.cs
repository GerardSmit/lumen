Console.WriteLine("a" == "a" ? "eq" : "ne");
Console.WriteLine(string.Equals("A", "a", StringComparison.OrdinalIgnoreCase));
Console.WriteLine(string.Compare("apple", "Apple", StringComparison.Ordinal) + " " + string.Compare("apple", "Apple", StringComparison.OrdinalIgnoreCase));
Console.WriteLine("abc".CompareTo("abd") + " " + "b".CompareTo("a") + " " + "".CompareTo("a") + " " + "a".CompareTo(null));
var l = new List<string> { "banana", "Apple", "cherry", "apple", "Banana" };
l.Sort(StringComparer.Ordinal); Console.WriteLine(string.Join(",", l));
l.Sort(StringComparer.OrdinalIgnoreCase); Console.WriteLine(string.Join(",", l.Select(x => x.ToLowerInvariant())));
Console.WriteLine("abc".StartsWith("AB", StringComparison.OrdinalIgnoreCase) + " " + "abc".IndexOf("C", StringComparison.OrdinalIgnoreCase));
Console.WriteLine("é".Normalize(System.Text.NormalizationForm.FormD).Length);
