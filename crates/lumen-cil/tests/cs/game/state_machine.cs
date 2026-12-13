var sm = new Machine();
foreach (var input in new[] { "go", "go", "stop", "hit", "go", "die", "go" }) { sm.Handle(input); Console.WriteLine(input + " -> " + sm.State); }
Console.WriteLine(string.Join(">", sm.History));
enum S { Idle, Walk, Run, Hurt, Dead }
class Machine { public S State = S.Idle; public List<S> History = new() { S.Idle };
  public void Handle(string i) { var n = (State, i) switch { (S.Dead, _) => S.Dead, (_, "die") => S.Dead, (S.Idle, "go") => S.Walk, (S.Walk, "go") => S.Run, (S.Run or S.Walk, "stop") => S.Idle, (_, "hit") => S.Hurt, (S.Hurt, "go") => S.Walk, _ => State }; if (n != State) { State = n; History.Add(n); } } }
