using System;
using System.Collections.Generic;

class Program {
    static void Main() {
        var list = new List<int>();
        for (int i = 0; i < 1_000_000; i++) list.Add(i % 1000);
        long sum = 0;
        for (int round = 0; round < 10; round++) {
            for (int i = 0; i < list.Count; i++) sum += list[i];
            foreach (int x in list) sum -= x >> 1;
        }
        Console.WriteLine(sum);
    }
}
