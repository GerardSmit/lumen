IA a = new Impl(); Console.WriteLine(a.F());
IA a2 = new Impl2(); Console.WriteLine(a2.F());
interface IA { string F() => "A"; }
interface IB : IA { string IA.F() => "B"; }
interface IC : IA { string IA.F() => "C"; }
class Impl : IB { }
class Impl2 : IB, IC { string IA.F() => "Impl2"; }
