Shape[] shapes = { new Circle(2), new Rect(3, 4), new Circle(0.5) };
foreach (var s in shapes) Console.WriteLine($"{s.GetType().Name} area={s.Area():F3} {s}");
abstract class Shape { public abstract double Area(); public override string ToString() => $"[{Describe()}]"; protected abstract string Describe(); }
class Circle(double r) : Shape { public override double Area() => Math.PI * r * r; protected override string Describe() => "r=" + r; }
class Rect(double w, double h) : Shape { public override double Area() => w * h; protected override string Describe() => $"{w}x{h}"; }
