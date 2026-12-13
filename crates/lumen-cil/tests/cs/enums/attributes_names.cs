Console.WriteLine(Enum.GetName(typeof(Dir), 2));
foreach (var n in Enum.GetNames(typeof(Dir))) Console.Write(n + ":" + (int)Enum.Parse(typeof(Dir), n) + " ");
Console.WriteLine();
var f = typeof(Dir).GetField("East")!;
Console.WriteLine(f.GetCustomAttributes(typeof(LabelAttribute), false).Length);
Console.WriteLine(((LabelAttribute)f.GetCustomAttributes(typeof(LabelAttribute), false)[0]).Text);
Console.WriteLine(nameof(Dir.North) + " " + nameof(Dir));
class LabelAttribute(string t) : Attribute { public string Text = t; }
enum Dir { North, [Label("right")] East, South, West }
