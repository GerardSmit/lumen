static void A() { try { Console.WriteLine("A try"); B(); } finally { Console.WriteLine("A finally"); } }
static void B() { try { Console.WriteLine("B try"); throw new Exception("x"); } finally { Console.WriteLine("B finally"); } }
try { A(); } catch (Exception e) { Console.WriteLine("caught " + e.Message); } finally { Console.WriteLine("outer finally"); }
Console.WriteLine(F());
static int F() { try { return 1; } finally { Console.WriteLine("F finally"); } }
static int G() { int x = 1; try { return x; } finally { x = 2; } }
Console.WriteLine(G());
