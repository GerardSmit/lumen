IShape[] a = { new Sq(2), new Ci(1) };
foreach (var s in a) Console.WriteLine($"{s.Name} {s.Area:F2}");
IShape i = a[0];
Console.WriteLine(i is Sq);
Console.WriteLine(i is Ci);
Console.WriteLine(i as Ci == null);
interface IShape { string Name { get; } double Area { get; } }
class Sq(double s) : IShape { public string Name => "sq"; public double Area => s * s; }
class Ci(double r) : IShape { public string Name => "ci"; public double Area => Math.PI * r * r; }
