unsafe
{
    int x = 5;
    int* px = &x;
    *px += 1;
    Console.WriteLine(x);
    long l = 0x0102030405060708;
    byte* pb = (byte*)&l;
    Console.WriteLine(pb[0]);
    Console.WriteLine(pb[7]);
    double d = 1.0;
    Console.WriteLine(*(long*)&d);
    var s = new Q { A = 1, B = 2 };
    Q* ps = &s;
    ps->A = 10;
    Console.WriteLine(s.A + ps->B);
    void* vp = &x;
    Console.WriteLine(*(int*)vp);
    byte* mem = stackalloc byte[4];
    for (int i = 0; i < 4; i++) mem[i] = (byte)(i + 1);
    Console.WriteLine(*(uint*)mem);
    int* ints = stackalloc int[3];
    ints[0] = 7; ints[2] = 9;
    Console.WriteLine(ints[0] + ints[1] + ints[2]);
    int* q = ints + 2;
    Console.WriteLine(q - ints);
    Console.WriteLine(*q);
    Q* qs = stackalloc Q[2];
    qs[1].B = 33;
    Console.WriteLine(qs[1].B + qs[0].A);
    Console.WriteLine(sizeof(Q));
    Console.WriteLine(sizeof(R));
    Console.WriteLine(sizeof(long));
}
struct Q { public int A, B; }
struct R { public byte X; public long Y; public byte Z; }