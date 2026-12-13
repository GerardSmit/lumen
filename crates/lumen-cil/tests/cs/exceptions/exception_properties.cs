var e = new InvalidOperationException("msg", new ArgumentException("inner"));
Console.WriteLine(e.Message + " " + e.InnerException!.Message + " " + e.GetBaseException().Message + " " + (e.StackTrace == null) + " " + (e.Source == null) + " " + e.HResult.ToString("X"));
try { throw e; } catch (Exception c) { Console.WriteLine(c.StackTrace != null); Console.WriteLine(ReferenceEquals(c, e)); }
Console.WriteLine(new Exception().Message);
Console.WriteLine(new ArgumentNullException("p").Message.Replace("\r", ""));
Console.WriteLine(new ArgumentOutOfRangeException("p", 5, "bad").Message.Replace("\r", "").Replace("\n", "|"));
Console.WriteLine(new DivideByZeroException().Message + "|" + new NullReferenceException().Message);
Console.WriteLine(new KeyNotFoundException().Message);
Console.WriteLine(new Exception("m").ToString().Split('\n')[0].TrimEnd('\r'));
