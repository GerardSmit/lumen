using System;
class T {
  static int Zero() { return 0; }
  static int Boom() { return 1 / Zero(); }
  static int Assigned() {
    int local = 0;
    try { Boom(); }
    catch when ((local = 9) == 9) { Console.WriteLine(local); }
    return local;
  }
  static int Rejected(int arg) {
    int local = 1;
    try { Boom(); }
    catch when ((local = 5) == 6 || (arg = 4) == 3) { return -1; }
    catch (DivideByZeroException) { Console.WriteLine(local); Console.WriteLine(arg); }
    return local + arg;
  }
  static void Main() {
    Console.WriteLine(Assigned());
    Console.WriteLine(Rejected(2));
  }
}
