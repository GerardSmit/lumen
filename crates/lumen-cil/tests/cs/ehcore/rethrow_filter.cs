using System;
class T {
  static int flag = 1;
  static void Log(int x) { Console.WriteLine(x); }
  static bool Filt(int x, bool r) { Log(x); return r; }
  static int Zero() { return 0; }
  static void Boom() { Log(1 / Zero()); }
  static int Rethrow() {
    try {
      try { Boom(); }
      catch (DivideByZeroException) { Log(1); throw; }
    } catch (DivideByZeroException) { Log(2); return 9; }
    return 0;
  }
  static int FilterBeforeFinally() {
    try {
      try { Boom(); }
      finally { Log(10); }
    } catch when (Filt(20, true)) { Log(30); }
    return 1;
  }
  static int FilterFalse() {
    try {
      try {
        try { Boom(); }
        catch when (Filt(40, false)) { Log(41); }
        finally { Log(42); }
      } catch when (Filt(43, true)) { Log(44); }
    } finally { Log(45); }
    return 2;
  }
  static int FilterUsesLocals() {
    int local = 5;
    try { Boom(); }
    catch when (local == 5 && flag == 1) { local = 6; Log(local); }
    return local;
  }
  static int FilterThrows() {
    try {
      try { Boom(); }
      catch when (Filt(50, 1 / Zero() == 0)) { Log(51); }
    } catch (DivideByZeroException) { Log(52); }
    return 3;
  }
  static int Replace() {
    try {
      try { Boom(); }
      finally { try { throw null; } catch (NullReferenceException) { Log(60); } }
    } catch (DivideByZeroException) { Log(61); }
    return 4;
  }
  static int ThrowInFinally() {
    try {
      try { Boom(); }
      finally { Log(70); throw null; }
    } catch (NullReferenceException) { Log(71); }
    catch (DivideByZeroException) { Log(72); }
    return 5;
  }
  static void Main() {
    Console.WriteLine(Rethrow());
    Console.WriteLine(FilterBeforeFinally());
    Console.WriteLine(FilterFalse());
    Console.WriteLine(FilterUsesLocals());
    Console.WriteLine(FilterThrows());
    Console.WriteLine(Replace());
    Console.WriteLine(ThrowInFinally());
  }
}
