int max = int.MaxValue, i300 = 300, big = 0, m1 = -1, imin = int.MinValue;
double d = 3e10;
try { Console.WriteLine(checked(max + 1)); } catch (OverflowException) { Console.WriteLine("ovf add"); }
Console.WriteLine(unchecked(max + 1));
try { Console.WriteLine(checked((byte)i300)); } catch (OverflowException) { Console.WriteLine("ovf conv"); }
Console.WriteLine(unchecked((byte)i300));
try { Console.WriteLine(checked(imin * m1)); } catch (OverflowException) { Console.WriteLine("ovf mul"); }
try { Console.WriteLine(checked((int)d)); } catch (OverflowException) { Console.WriteLine("ovf d2i"); }
try { Console.WriteLine(checked((uint)m1)); } catch (OverflowException) { Console.WriteLine("ovf neg2u"); }
try { checked { long l = long.MaxValue; l++; } } catch (OverflowException) { Console.WriteLine("ovf inc"); }
try { Console.WriteLine(checked(-imin)); } catch (OverflowException) { Console.WriteLine("ovf neg"); }
try { Console.WriteLine(Math.Abs(imin)); } catch (OverflowException) { Console.WriteLine("ovf abs"); }
Console.WriteLine(checked((long)max + 1));
uint u = 3000000000u;
Console.WriteLine(unchecked((int)u));
try { Console.WriteLine(checked((int)u)); } catch (OverflowException) { Console.WriteLine("ovf u2i"); }
