static async Task Thrower() { await Task.Yield(); throw new InvalidOperationException("async boom"); }
static async Task ThrowSync() { throw new ArgumentException("sync boom"); }
try { await Thrower(); } catch (InvalidOperationException e) { Console.WriteLine("caught " + e.Message); }
var t = ThrowSync();
Console.WriteLine(t.IsFaulted + " " + t.Status);
try { await t; } catch (ArgumentException e) { Console.WriteLine("caught2 " + e.Message); }
try { t.Wait(); } catch (AggregateException e) { Console.WriteLine("agg " + e.InnerException!.Message); }
var tcs = new TaskCompletionSource<int>();
tcs.SetException(new Exception("tcs ex"));
try { await tcs.Task; } catch (Exception e) { Console.WriteLine(e.Message); }
var c = new TaskCompletionSource<int>(); c.SetCanceled();
try { await c.Task; } catch (TaskCanceledException) { Console.WriteLine("cancelled " + c.Task.IsCanceled); }
