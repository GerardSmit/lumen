var go = new GameObject("hero");
go.Add(new Mover { Speed = 2 });
go.Add(new Health { Hp = 10 });
go.Add(new Spinner());
for (int i = 0; i < 3; i++) go.Update(1f);
Console.WriteLine(go.Get<Mover>()!.X + " " + go.Get<Health>()!.Hp + " " + go.Get<Spinner>()!.Angle);
go.Get<Health>()!.Damage(4);
Console.WriteLine(go.Get<Health>()!.Hp + " " + go.Has<Mover>() + " " + go.Has<GameObject>());
go.Destroy(); Console.WriteLine(go.Alive + " " + go.Components.Count);
abstract class Behaviour { public GameObject Owner = null!; public virtual void Start() { } public abstract void Update(float dt); public virtual void OnDestroy() { Console.WriteLine("destroy " + GetType().Name); } }
class Mover : Behaviour { public float Speed; public float X; public override void Update(float dt) => X += Speed * dt; }
class Health : Behaviour { public int Hp; public override void Update(float dt) { if (Hp < 0) Hp = 0; } public void Damage(int n) => Hp -= n; }
class Spinner : Behaviour { public float Angle; public override void Start() => Angle = 90; public override void Update(float dt) => Angle = (Angle + 45 * dt) % 360; }
class GameObject(string name) { public string Name = name; public bool Alive = true; public List<Behaviour> Components = new();
  public void Add(Behaviour b) { b.Owner = this; Components.Add(b); b.Start(); }
  public T? Get<T>() where T : Behaviour { foreach (var c in Components) if (c is T t) return t; return null; }
  public bool Has<T>() => Components.Any(c => c is T);
  public void Update(float dt) { foreach (var c in Components) c.Update(dt); }
  public void Destroy() { foreach (var c in Components) c.OnDestroy(); Components.Clear(); Alive = false; } }
