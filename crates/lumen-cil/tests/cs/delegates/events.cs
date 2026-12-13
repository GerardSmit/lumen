var b = new Button();
b.Click += (s, e) => Console.WriteLine("h1 " + e);
EventHandler<int> h2 = (s, e) => Console.WriteLine("h2 " + e * 2);
b.Click += h2;
b.Fire(5);
b.Click -= h2;
b.Fire(6);
b.Plain += () => Console.WriteLine("plain");
b.FirePlain();
class Button { public event EventHandler<int>? Click; public event Action? Plain;
  public void Fire(int v) => Click?.Invoke(this, v); public void FirePlain() => Plain?.Invoke(); }
