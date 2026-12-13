foreach (Level l in Enum.GetValues<Level>()) Console.WriteLine(l + " " + Name(l) + " " + Next(l));
Console.WriteLine(Level.Hi - Level.Lo);
Console.WriteLine((Level)((int)Level.Lo + 1));
Console.WriteLine(Level.Lo == (Level)0);
static string Name(Level l) => l switch { Level.Lo => "low", Level.Mid => "middle", Level.Hi => "high", _ => "?" };
static Level Next(Level l) => l == Level.Hi ? Level.Lo : l + 1;
enum Level { Lo, Mid, Hi }
