var bus = new EventBus();
int score = 0;
bus.Subscribe<Hit>(h => { score += h.Damage; Console.WriteLine("hit " + h.Damage); });
bus.Subscribe<Hit>(h => { if (h.Damage > 5) bus.Publish(new Crit(h.Damage * 2)); });
bus.Subscribe<Crit>(c => Console.WriteLine("crit " + c.Total));
var sub = bus.Subscribe<Spawn>(s => Console.WriteLine("spawn " + s.Name));
bus.Publish(new Hit(3)); bus.Publish(new Hit(8)); bus.Publish(new Spawn("orc"));
sub.Dispose(); bus.Publish(new Spawn("gone"));
Console.WriteLine(score + " " + bus.Count);
record Hit(int Damage); record Crit(int Total); record Spawn(string Name);
class EventBus { readonly Dictionary<Type, List<Delegate>> h = new();
  public int Count => h.Values.Sum(l => l.Count);
  public IDisposable Subscribe<T>(Action<T> a) { if (!h.TryGetValue(typeof(T), out var l)) h[typeof(T)] = l = new(); l.Add(a); return new Unsub(() => l.Remove(a)); }
  public void Publish<T>(T e) { if (h.TryGetValue(typeof(T), out var l)) foreach (var d in l.ToArray()) ((Action<T>)d)(e); }
  sealed class Unsub(Action a) : IDisposable { public void Dispose() => a(); } }
