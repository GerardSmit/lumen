using System;

static class Program
{
    static double Sum(double x, double n)
    {
        var values = new double[2];
        var alias = values;
        double sum = 0;
        for (int i = 0; i < n; ++i)
        {
            int slot = i & 1;
            if (i != 1) alias[slot] += x;
            sum += values[slot];
        }
        return sum;
    }

    static double Make(int seed)
    {
        double v = 0;
        for (int i = 0; i < seed; ++i) v += 1;
        return v;
    }

    static void Main()
    {
        double[] xs = { Make(2), Make(2), Make(2), -Make(1) };
        double[] ns = { Make(0), Make(1), Make(4), Make(4) };
        for (int i = 0; i < xs.Length; ++i) Console.WriteLine(Sum(xs[i], ns[i]));
    }
}
