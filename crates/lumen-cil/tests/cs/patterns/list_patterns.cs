static string L(int[] a) => a switch { [] => "empty", [1] => "one", [var x, var y] => "two" + (x + y), [1, .., 9] => "1..9", [_, .. var mid, _] => "mid" + mid.Length, [_] => "single" };
Console.WriteLine(L(new int[0]) + " " + L(new[] { 1 }) + " " + L(new[] { 5 }) + " " + L(new[] { 2, 3 }) + " " + L(new[] { 1, 2, 3, 9 }) + " " + L(new[] { 4, 5, 6, 7 }));
Console.WriteLine(new[] { 1, 2, 3 } is [1, ..]);
Console.WriteLine(new[] { 1, 2, 3 } is [.., 3]);
Console.WriteLine("hello" is ['h', .., 'o']);
if (new List<int> { 1, 2, 3 } is [var f, .. var rest]) Console.WriteLine(f + " " + rest.Count);
Console.WriteLine(new[] { "a", "b" } is [string s1, string s2] ? s1 + s2 : "");
Console.WriteLine(new[] { 1, 2 } is [> 0, > 0]);
