using System;
using System.Runtime.ExceptionServices;
class T {
  static int Zero() { return 0; }
  static int Boom() { return 1 / Zero(); }
  static void Throw(ExceptionDispatchInfo edi) { edi.Throw(); }
  static void Show(Exception e) {
    foreach (var line in e.StackTrace.Split('\n')) Console.WriteLine(line.TrimEnd('\r'));
  }
  static void Main() {
    ExceptionDispatchInfo edi = null;
    try { Boom(); } catch (Exception e) { edi = ExceptionDispatchInfo.Capture(e); }
    try { Throw(edi); } catch (Exception e) { Show(e); }
    Console.WriteLine("--");
    try { Throw(edi); } catch (Exception e) { Show(e); }
    Console.WriteLine("--");
    try { throw edi.SourceException; } catch (Exception e) { Show(e); }
  }
}
