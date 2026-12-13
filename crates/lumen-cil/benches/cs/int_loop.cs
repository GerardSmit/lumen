using System;

class Program {
    static int Run(int n) {
        int s = 0;
        for (int i = 0; i < n; i++) {
            s += i ^ (i >> 3);
            if ((i & 1023) == 0) s &= 0xffffff;
        }
        return s;
    }

    static void Main() {
        Console.WriteLine(Run(10_000_000));
    }
}
