using System;
using System.Runtime.InteropServices;
using System.Threading;
class T {
  static int shared;
  static void Main() {
    var o = new object();
    var h = GCHandle.Alloc(o);
    Console.WriteLine(ReferenceEquals(h.Target, o));
    h.Free();
    var t = new Thread(() => { shared = 42; Console.WriteLine("in thread"); });
    Console.WriteLine("created");
    t.Start();
    t.Join();
    Console.WriteLine(shared);
    lock (o) { Console.WriteLine("locked"); }
    Console.WriteLine(Thread.CurrentThread.IsBackground);
  }
}
