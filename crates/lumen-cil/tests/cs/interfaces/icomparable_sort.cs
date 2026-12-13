var l = new List<Person> { new("bob", 30), new("al", 25), new("cy", 30), new("di", 20) };
l.Sort();
Console.WriteLine(string.Join(" ", l));
l.Sort((a, b) => string.CompareOrdinal(a.Name, b.Name));
Console.WriteLine(string.Join(" ", l));
Console.WriteLine(l.Max()!.Name + " " + l.Min()!.Name);
Console.WriteLine(new Person("a", 1).CompareTo(new Person("b", 1)));
class Person(string n, int age) : IComparable<Person> {
  public string Name = n; public int Age = age;
  public int CompareTo(Person? o) { int c = Age.CompareTo(o!.Age); return c != 0 ? c : string.CompareOrdinal(Name, o.Name); }
  public override string ToString() => Name + Age;
}
