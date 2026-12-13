using System;
class T {
  static void Main() {
    int sum = 0;
    for (int i = 0; i < 100; i++) sum += i;
    Console.WriteLine(sum);
    int n = 10, f = 1;
    while (n > 1) { f *= n; n--; }
    Console.WriteLine(f);
    int k = 0;
    do { k += 3; } while (k < 20);
    Console.WriteLine(k);
    long big = 0;
    for (int i = 0; i < 1000; i++) for (int j = 0; j < 100; j++) big += i ^ j;
    Console.WriteLine(big);
    for (int i = 0; i < 10; i++) { if (i == 3) continue; if (i == 7) break; Console.WriteLine(i); }
  }
}
