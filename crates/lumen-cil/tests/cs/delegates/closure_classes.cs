int x = 5;
Func1 add = y => x + y;
Console.WriteLine(add(10));
x = 100;
Console.WriteLine(add(10));
Func1 mk = MakeAdder(7)(0) == 7 ? MakeAdder(7) : null;
Console.WriteLine(mk(3));
Func0 counter = MakeCounter();
Console.WriteLine(counter());
Console.WriteLine(counter());
Console.WriteLine(counter());
Func1 compose = Compose(y => y + 1, y => y * 10);
Console.WriteLine(compose(4));
Func0[] fs = null;
int total = 0;
for (int i = 0; i < 4; i++) { int j = i; Func0 f = () => j * j; total += f(); }
Console.WriteLine(total);

static Func1 MakeAdder(int n) => v => v + n;
static Func0 MakeCounter() { int c = 0; return () => ++c; }
static Func1 Compose(Func1 f, Func1 g) => v => g(f(v));

delegate int Func0();
delegate int Func1(int x);
