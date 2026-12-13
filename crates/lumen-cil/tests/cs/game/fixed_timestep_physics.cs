float y = 100, vy = 0; const float g = -9.81f, dt = 1f / 60f;
int frames = 0;
while (y > 0 && frames < 1000) { vy += g * dt; y += vy * dt; frames++; }
Console.WriteLine(frames + " " + y.ToString("F4") + " " + vy.ToString("F4"));
var bodies = new Body[3]; for (int i = 0; i < 3; i++) bodies[i] = new Body { X = i * 2f, V = 1f - i };
for (int s = 0; s < 120; s++) { foreach (ref var b in bodies.AsSpan()) { b.X += b.V * dt; if (b.X < 0 || b.X > 4) b.V = -b.V; } }
foreach (var b in bodies) Console.WriteLine($"{b.X:F3} {b.V}");
double acc = 0; for (int i = 0; i < 1000; i++) acc += 0.1; Console.WriteLine(acc.ToString("R") + " " + (float)acc);
struct Body { public float X, V; }
