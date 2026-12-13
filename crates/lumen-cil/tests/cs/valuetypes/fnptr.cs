unsafe
{
    delegate*<int, int> f = &Twice;
    Console.WriteLine(f(21));
    delegate*<int, int, int> g = &Add;
    Console.WriteLine(g(3, 4));
}
static int Twice(int x) => x * 2;
static int Add(int a, int b) => a + b;