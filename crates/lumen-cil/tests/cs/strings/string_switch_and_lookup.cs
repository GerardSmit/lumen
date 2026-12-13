foreach (var s in new[] { "one", "two", "three", "four", "ONE", null }) Console.Write(Num(s) + " ");
Console.WriteLine();
static int Num(string? s) { switch (s) { case "one": return 1; case "two": return 2; case "three": return 3; case null: return -1; default: return 0; } }
static string Kind(string s) => s switch { "a" or "b" => "ab", ['c', ..] => "c-start", { Length: > 3 } => "long", _ => "other" };
Console.WriteLine(Kind("a") + Kind("cat") + Kind("hello") + Kind("zz"));
