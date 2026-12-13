var a = new A(); var b = new B();
Console.WriteLine(a.Clone().GetType().Name + " " + b.Clone().GetType().Name + " " + A.Count + " " + B.Count);
Console.WriteLine(Make<A>().Id + " " + Make<B>().Id);
static T Make<T>() where T : Entity<T>, new() { var t = new T(); t.Id = Entity<T>.Next(); return t; }
abstract class Entity<T> where T : Entity<T>, new() { public static int Count; public int Id; static int n; public static int Next() => ++n; public T Clone() { Count++; return new T { Id = Id }; } }
class A : Entity<A> { } class B : Entity<B> { }
