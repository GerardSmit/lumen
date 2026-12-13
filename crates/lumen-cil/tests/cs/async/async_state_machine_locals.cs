static async Task<string> F(int n) {
    var sb = new System.Text.StringBuilder();
    for (int i = 0; i < n; i++) { string s = "i" + i; await Task.Yield(); sb.Append(s).Append(','); }
    double d = 1.5; long l = 1L << 40; byte b = 7; (int, string) tup = (n, "t");
    await Task.Yield();
    return sb + $"{d} {l} {b} {tup}";
}
Console.WriteLine(await F(3));
