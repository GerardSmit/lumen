Console.WriteLine(Create<Cat>().Speak() + Create<Dog>().Speak());
Console.WriteLine(Cat.Kind + Dog.Kind);
Console.WriteLine(Describe<Cat>());
static T Create<T>() where T : IAnimal<T> => T.Make();
static string Describe<T>() where T : IAnimal<T> => T.Kind;
interface IAnimal<T> where T : IAnimal<T> { static abstract T Make(); static abstract string Kind { get; } string Speak(); }
class Cat : IAnimal<Cat> { public static Cat Make() => new(); public static string Kind => "cat"; public string Speak() => "meow"; }
class Dog : IAnimal<Dog> { public static Dog Make() => new(); public static string Kind => "dog"; public string Speak() => "woof"; }
