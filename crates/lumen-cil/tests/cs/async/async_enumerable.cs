static async IAsyncEnumerable<int> Gen(int n) { for (int i = 0; i < n; i++) { await Task.Yield(); yield return i * i; } }
await foreach (var x in Gen(5)) Console.Write(x + " ");
Console.WriteLine();
int sum = 0;
await foreach (var x in Gen(4)) sum += x;
Console.WriteLine(sum);
await using var e = Gen(3).GetAsyncEnumerator();
while (await e.MoveNextAsync()) Console.Write("[" + e.Current + "]");
Console.WriteLine();
