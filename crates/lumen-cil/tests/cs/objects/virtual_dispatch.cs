Animal a = new Dog();
Console.WriteLine(a.Speak());
Animal b = new Puppy();
Console.WriteLine(b.Speak());
Console.WriteLine(((Dog)b).Speak());
Console.WriteLine(b.Name);
Animal c = new Animal();
Console.WriteLine(c.Speak());
Console.WriteLine(a.Kind() + " " + b.Kind());
class Animal { public virtual string Speak() => "..."; public virtual string Name => "animal"; public string Kind() => GetType().Name; }
class Dog : Animal { public override string Speak() => "woof"; public override string Name => "dog"; }
class Puppy : Dog { public override string Speak() => base.Speak() + "!"; }
