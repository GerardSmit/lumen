object o = "str";
try { int i = (int)o; } catch (InvalidCastException e) { Console.WriteLine("ICE " + e.GetType().Name); }
object n = 5;
try { long l = (long)n; } catch (InvalidCastException) { Console.WriteLine("unbox long fail"); }
Console.WriteLine((long)(int)n);
Animal a = new Animal();
try { Dog d = (Dog)a; } catch (InvalidCastException) { Console.WriteLine("down fail"); }
Console.WriteLine((a as Dog) == null);
Animal dd = new Dog();
Console.WriteLine((dd as Dog) != null);
try { object[] arr = new string[1]; arr[0] = 1; } catch (ArrayTypeMismatchException) { Console.WriteLine("ATME"); }
class Animal { } class Dog : Animal { }
