Base b = new Derived();
Console.WriteLine(b.Get<int>(5));
Console.WriteLine(b.Get<string>("s"));
Console.WriteLine(b.Get<double>(1.5));
Base c = new Base();
Console.WriteLine(c.Get<int>(5));
class Base { public virtual string Get<T>(T t) => "Base:" + typeof(T).Name + ":" + t; }
class Derived : Base { public override string Get<T>(T t) => "Derived:" + typeof(T).Name + ":" + t + "/" + base.Get(t); }
