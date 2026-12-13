try { Console.WriteLine(Bad.V); } catch (TypeInitializationException e) { Console.WriteLine("TIE " + e.InnerException!.GetType().Name + " " + e.InnerException.Message); }
try { Console.WriteLine(Bad.V); } catch (TypeInitializationException e) { Console.WriteLine("TIE again " + e.TypeName); }
class Bad { public static int V = Boom(); static int Boom() => throw new InvalidOperationException("cctor"); }
