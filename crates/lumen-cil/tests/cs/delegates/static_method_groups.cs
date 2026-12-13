Op add = Add;
Op mul = Mul;
Console.WriteLine(add(3, 4));
Console.WriteLine(mul(3, 4));
Console.WriteLine(Apply(add, 10, 20));
Console.WriteLine(Apply(mul, 10, 20));
Op pick = Yes() ? add : mul;
Console.WriteLine(pick(6, 7));
Act hello = Hello;
hello();
hello();
Counter(1);
Counter(2);
Console.WriteLine(Chain(Inc, 5));

static int Add(int a, int b) => a + b;
static int Mul(int a, int b) => a * b;
static int Apply(Op f, int x, int y) => f(x, y);
static void Hello() => Console.WriteLine("hello");
static void Counter(int n) { Act a = Hello; for (int i = 0; i < n; i++) a(); }
static bool Yes() => true;
static int Inc(int x) => x + 1;
static int Chain(Func1 f, int x) => f(f(f(x)));

delegate int Op(int a, int b);
delegate void Act();
delegate int Func1(int x);
