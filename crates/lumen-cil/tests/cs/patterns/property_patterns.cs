var items = new object[] { new Pt(0, 0), new Pt(3, 0), new Pt(0, 4), new Pt(2, 2), new Circ(new Pt(1, 1), 5), "s", null };
foreach (var i in items) Console.Write(D(i) + "; ");
Console.WriteLine();
static string D(object? o) => o switch { Pt { X: 0, Y: 0 } => "origin", Pt { Y: 0 } => "x-axis", Pt { X: 0 } => "y-axis", Pt { X: var x, Y: var y } when x == y => "diag", Pt => "pt", Circ { Center.X: 1, R: > 3 } => "bigc", Circ => "c", string { Length: 1 } => "ch", null => "null", _ => "?" };
record Pt(int X, int Y); record Circ(Pt Center, int R);
