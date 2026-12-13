unchecked {
double nan = double.NaN, inf = double.PositiveInfinity;
Console.WriteLine(nan == nan); Console.WriteLine(nan != nan); Console.WriteLine(nan < 1); Console.WriteLine(nan > 1); Console.WriteLine(double.IsNaN(nan));
Console.WriteLine(nan.Equals(nan) + " " + nan.CompareTo(1) + " " + 1.0.CompareTo(nan) + " " + nan.CompareTo(nan));
Console.WriteLine(inf + " " + -inf + " " + (inf - inf) + " " + (inf * 0) + " " + (1 / inf) + " " + (inf == inf + 1));
Console.WriteLine(1.0 / 0 + " " + -1.0 / 0 + " " + 0.0 / 0 + " " + 5.0 % 0 + " " + 1.0 % inf);
double z = -0.0;
Console.WriteLine(z + " " + (z == 0.0) + " " + (1 / z) + " " + z.Equals(0.0) + " " + double.IsNegative(z) + " " + BitConverter.DoubleToInt64Bits(z) + " " + Math.Sign(z) + " " + (0.0 - 0.0) + " " + (-z));
Console.WriteLine(Math.Max(0.0, -0.0) + " " + Math.Min(0.0, -0.0) + " " + Math.Max(nan, 1) + " " + Math.Min(1, nan) + " " + Math.Round(-0.4));
Console.WriteLine(double.Epsilon + " " + double.MaxValue * 2 + " " + float.NaN + " " + float.PositiveInfinity + " " + (float)1e40 + " " + (float)1e-50);
Console.WriteLine((int)nan + " " + (int)inf + " " + (long)-inf + " " + (byte)300.5 + " " + (int)-0.9 + " " + (uint)-1.5 + " " + (int)2147483648.0);
Console.WriteLine(0.1 + 0.2 == 0.3);
Console.WriteLine(Math.Abs(0.1 + 0.2 - 0.3) < 1e-15);
}
