IBox<int> b = new Box<int>(5);
Console.WriteLine(b.Get());
IBox<string> s = new Box<string>("q");
Console.WriteLine(s.Get());
object o = b;
Console.WriteLine(o is IBox<int>);
Console.WriteLine(o is IBox<string>);
IBoth x = new Both();
Console.WriteLine(((IBox<int>)x).Get() + " " + ((IBox<string>)x).Get());
interface IBox<T> { T Get(); }
class Box<T>(T v) : IBox<T> { public T Get() => v; }
interface IBoth : IBox<int>, IBox<string> { }
class Both : IBoth { int IBox<int>.Get() => 1; string IBox<string>.Get() => "one"; }
