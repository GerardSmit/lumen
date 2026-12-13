Console.WriteLine(Color.Green + " " + (int)Color.Green + " " + (Color)2);
Console.WriteLine((Color)99);
Console.WriteLine(Enum.Parse<Color>("Blue") + " " + Enum.TryParse<Color>("nope", out var c) + " " + c);
Console.WriteLine(Enum.TryParse<Color>("green", true, out var g) + " " + g);
Console.WriteLine(string.Join(",", Enum.GetNames<Color>()));
Console.WriteLine(string.Join(",", Enum.GetValues<Color>()));
Console.WriteLine(Color.Red < Color.Blue);
Console.WriteLine(Color.Red + 2);
Console.WriteLine(typeof(Color).IsEnum + " " + Enum.GetUnderlyingType(typeof(Color)));
Console.WriteLine(Color.Blue.ToString("D") + " " + Color.Blue.ToString("X") + " " + Color.Blue.ToString("G"));
switch (Color.Green) { case Color.Red: Console.WriteLine("r"); break; case Color.Green: Console.WriteLine("g"); break; }
enum Color { Red, Green, Blue }
