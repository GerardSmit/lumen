Console.WriteLine(char.IsDigit('5') + " " + char.IsLetter('x') + " " + char.IsWhiteSpace(' ') + " " + char.IsUpper('A') + " " + char.IsPunctuation('!'));
Console.WriteLine(char.ToUpperInvariant('a') + " " + char.ToLowerInvariant('Q') + " " + (int)'A' + " " + (char)66 + " " + (char)('a' + 2));
Console.WriteLine(char.GetNumericValue('7') + " " + ('7' - '0') + " " + char.IsLetterOrDigit('_') + " " + char.IsSymbol('+'));
Console.WriteLine('a' < 'b');
Console.WriteLine("abc"[1] + " " + ("abc"[1] + 1) + " " + (char)("abc"[1] + 1));
char c = 'x'; c++;
Console.WriteLine(c);
Console.WriteLine(char.ConvertFromUtf32(0x1F600).Length + " " + char.IsSurrogate("\U0001F600", 0) + " " + char.ConvertToUtf32("\U0001F600", 0));
Console.WriteLine(char.MaxValue + 0);
