object e = DayOfWeek.Friday;
Console.WriteLine(e.GetType().Name + " " + e + " " + (int)e);
Console.WriteLine(e is DayOfWeek);
Console.WriteLine(e is int);
Console.WriteLine(Enum.IsDefined(typeof(DayOfWeek), 3));
Console.WriteLine(Enum.GetName(typeof(DayOfWeek), 0));
Enum x = Color.Green;
Console.WriteLine(x + " " + x.GetHashCode() + " " + x.CompareTo(Color.Blue));
Console.WriteLine(((Enum)Color.Red).Equals(Color.Red) + " " + e.Equals(5));
enum Color { Red, Green, Blue }
