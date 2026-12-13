var world = new World();
world.Spawn(new Entity("player", new Vec2(0, 0), new Vec2(1, 2)));
world.Spawn(new Entity("enemy", new Vec2(10, 10), new Vec2(-1, -1)));
world.Spawn(new Entity("rock", new Vec2(5, 5), Vec2.Zero));
for (int t = 0; t < 5; t++) world.Update(1f / 2f);
foreach (var e in world.Entities) Console.WriteLine($"{e.Name}: {e.Pos} v={e.Vel} age={e.Age:F1}");
Console.WriteLine(world.Count + " " + world.TotalDistance().ToString("F3"));
readonly record struct Vec2(float X, float Y) {
  public static readonly Vec2 Zero = new(0, 0);
  public static Vec2 operator +(Vec2 a, Vec2 b) => new(a.X + b.X, a.Y + b.Y);
  public static Vec2 operator *(Vec2 a, float k) => new(a.X * k, a.Y * k);
  public float Length => MathF.Sqrt(X * X + Y * Y);
  public override string ToString() => $"({X:F1},{Y:F1})";
}
class Entity(string name, Vec2 pos, Vec2 vel) { public string Name = name; public Vec2 Pos = pos; public Vec2 Vel = vel; public float Age;
  public void Update(float dt) { Pos += Vel * dt; Age += dt; } }
class World { readonly List<Entity> list = new(); public IReadOnlyList<Entity> Entities => list; public int Count => list.Count;
  public void Spawn(Entity e) => list.Add(e);
  public void Update(float dt) { foreach (var e in list) e.Update(dt); }
  public double TotalDistance() { double d = 0; foreach (var e in list) d += e.Pos.Length; return d; } }
