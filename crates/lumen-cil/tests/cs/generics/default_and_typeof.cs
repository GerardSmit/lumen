Console.WriteLine(D<int>() + " " + D<string>() + " " + D<bool>() + " " + D<double>() + " " + D<char>().CompareTo('\0'));
Console.WriteLine(D<int?>() == null);
Console.WriteLine(TN<int>() + TN<List<string>>() + TN<int[]>() + TN<Dictionary<int, List<string>>>());
Console.WriteLine(typeof(List<>).IsGenericTypeDefinition + " " + typeof(List<int>).IsGenericType);
Console.WriteLine(typeof(List<int>).GetGenericArguments()[0].Name);
static T? D<T>() => default;
static string TN<T>() => typeof(T).ToString();
