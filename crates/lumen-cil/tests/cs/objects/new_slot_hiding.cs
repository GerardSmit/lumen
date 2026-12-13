var d = new D();
B b = d;
Console.WriteLine(b.F() + " " + d.F());
Console.WriteLine(b.G() + " " + d.G());
Console.WriteLine(((I)d).H() + " " + ((I)b).H());
class B : I { public string F() => "B.F"; public virtual string G() => "B.G"; public string H() => "B.H"; }
class D : B { public new string F() => "D.F"; public new virtual string G() => "D.G"; }
interface I { string H(); }
