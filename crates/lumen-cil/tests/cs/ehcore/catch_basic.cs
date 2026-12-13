using System;
class T {
  static int Div(int a, int b) {
    try { return a / b; }
    catch (DivideByZeroException) { return -1; }
  }
  static int Rem(int a, int b) {
    try { return a % b; }
    catch (DivideByZeroException) { Console.WriteLine(100); return -2; }
    finally { Console.WriteLine(101); }
  }
  static int Ovf(int a) {
    try { return checked(a + 1); }
    catch (OverflowException) { return -3; }
  }
  static int Conv(long a) {
    try { return checked((int)a); }
    catch (OverflowException) { return -4; }
  }
  static int Nre() {
    try { throw null; }
    catch (NullReferenceException) { return -5; }
  }
  static int Typed() {
    try { return 5 / (Conv(0) - 0); }
    catch (ArithmeticException) { return -6; }
  }
  static int Any(int a) {
    try { return 10 / a; }
    catch { return -7; }
  }
  static int Object(int a) {
    try { return 10 / a; }
    catch (Exception) { return -8; }
  }
  static void Main() {
    Console.WriteLine(Div(10, 2));
    Console.WriteLine(Div(1, 0));
    Console.WriteLine(Rem(7, 3));
    Console.WriteLine(Rem(7, 0));
    Console.WriteLine(Ovf(1));
    Console.WriteLine(Ovf(int.MaxValue));
    Console.WriteLine(Conv(5));
    Console.WriteLine(Conv(5000000000L));
    Console.WriteLine(Nre());
    Console.WriteLine(Typed());
    Console.WriteLine(Any(2));
    Console.WriteLine(Any(0));
    Console.WriteLine(Object(0));
  }
}
