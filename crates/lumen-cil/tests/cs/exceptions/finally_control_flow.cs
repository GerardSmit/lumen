for (int i = 0; i < 3; i++) {
    try { if (i == 1) continue; Console.WriteLine("body " + i); }
    finally { Console.WriteLine("finally " + i); }
}
for (int i = 0; i < 3; i++) {
    try { if (i == 1) break; }
    finally { Console.WriteLine("f " + i); }
}
Console.WriteLine(Ret());
static string Ret() {
    try { try { return "inner"; } finally { Console.WriteLine("f-in"); } }
    finally { Console.WriteLine("f-out"); }
}
static int Override() { int i = 0; try { i = 1; return i; } finally { i = 2; Console.WriteLine("i=" + i); } }
Console.WriteLine(Override());
