try { Task.WhenAll(Task.Run(() => { throw new ArgumentException("a"); }), Task.Run(() => { throw new InvalidOperationException("b"); })).Wait(); }
catch (AggregateException e) { Console.WriteLine(e.InnerExceptions.Count + " " + string.Join(",", e.InnerExceptions.Select(x => x.GetType().Name).Order())); }
var ag = new AggregateException(new Exception("x"), new Exception("y"));
Console.WriteLine(ag.InnerExceptions.Count + " " + ag.InnerException!.Message + " " + ag.Flatten().InnerExceptions.Count);
try { await Task.WhenAll(Task.FromException(new Exception("one")), Task.FromException(new Exception("two"))); } catch (Exception e) { Console.WriteLine(e.Message); }
