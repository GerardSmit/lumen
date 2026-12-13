// features: runtime-async
static async Task Thrower(bool yield) { if (yield) await Task.Yield(); throw new InvalidOperationException("ra boom"); }
foreach (var y in new[] { false, true }) { try { await Thrower(y); } catch (InvalidOperationException e) { Console.WriteLine("caught " + e.Message + " " + y); } }
static async Task<int> Safe() { try { await Thrower(true); return 0; } catch { await Task.Yield(); return 1; } finally { Console.WriteLine("fin"); } }
Console.WriteLine(await Safe());
