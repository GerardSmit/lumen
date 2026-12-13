var sb = new System.Text.StringBuilder();
for (int i = 0; i < 2000; i++) { sb.Append(i % 7).Append(i % 3 == 0 ? "," : ""); }
Console.WriteLine(sb.Length + " " + sb.ToString().GetHashCode().Equals(sb.ToString().GetHashCode()));
var s = ""; for (int i = 0; i < 200; i++) s += (char)('a' + i % 26); Console.WriteLine(s.Length + " " + s[^1] + " " + s.Count(c => c == 'a'));
var words = string.Join(" ", Enumerable.Range(0, 50).Select(i => "w" + i)); Console.WriteLine(words.Split(' ').Length + " " + words.Length);
Console.WriteLine(string.Join(",", Enumerable.Range(1, 5).Select(i => $"{i,3}{i * i,4:D3}")));
Console.WriteLine(string.Concat(Enumerable.Range(0, 5).Select(i => i.ToString("X2"))));
