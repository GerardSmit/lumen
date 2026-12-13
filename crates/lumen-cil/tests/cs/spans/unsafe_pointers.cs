unsafe {
    int[] a = { 1, 2, 3, 4 };
    fixed (int* p = a) { p[1] = 20; *(p + 2) = 30; int* q = p + 3; *q = 40; Console.WriteLine((q - p) + " " + *p); }
    Console.WriteLine(string.Join(",", a));
    int x = 5; int* px = &x; *px += 1; Console.WriteLine(x);
    long l = 0x0102030405060708; byte* pb = (byte*)&l; Console.WriteLine(pb[0] + " " + pb[7]);
    double d = 1.0; Console.WriteLine(*(long*)&d);
    var s = new S { A = 1, B = 2 }; S* ps = &s; ps->A = 10; Console.WriteLine(s.A + ps->B);
    fixed (char* c = "hi") Console.WriteLine(c[0] + "" + c[1] + (int)c[2]);
    void* vp = &x; Console.WriteLine(*(int*)vp);
    byte* mem = stackalloc byte[4]; for (int i = 0; i < 4; i++) mem[i] = (byte)(i + 1); Console.WriteLine(*(uint*)mem);
}
struct S { public int A, B; }
