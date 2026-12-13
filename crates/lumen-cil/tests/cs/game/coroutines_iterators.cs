var sched = new Scheduler();
sched.Start(Walk("a", 3)); sched.Start(Walk("b", 2)); sched.Start(Wait(2, "c"));
int tick = 0; while (sched.Active > 0 && tick < 20) { Console.Write(tick + ": "); sched.Tick(); tick++; Console.WriteLine(); }
static IEnumerator<int> Walk(string n, int steps) { for (int i = 0; i < steps; i++) { Console.Write(n + i + " "); yield return 0; } }
static IEnumerator<int> Wait(int ticks, string msg) { for (int i = 0; i < ticks; i++) yield return 0; Console.Write(msg + "! "); }
class Scheduler { List<IEnumerator<int>> co = new(); public int Active => co.Count;
  public void Start(IEnumerator<int> e) => co.Add(e);
  public void Tick() { for (int i = co.Count - 1; i >= 0; i--) if (!co[i].MoveNext()) co.RemoveAt(i); } }
