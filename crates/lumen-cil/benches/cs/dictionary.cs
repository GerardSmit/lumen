using System;
using System.Collections.Generic;

class Program {
    static void Main() {
        var dict = new Dictionary<int, int>();
        for (int i = 0; i < 200_000; i++) dict[i * 7] = i;
        long sum = 0;
        for (int round = 0; round < 5; round++) {
            for (int i = 0; i < 200_000; i++) {
                if (dict.TryGetValue(i * 7, out int v)) sum += v;
                if (dict.ContainsKey(i * 7 + 1)) sum--;
            }
        }
        Console.WriteLine($"{dict.Count} {sum}");
    }
}
