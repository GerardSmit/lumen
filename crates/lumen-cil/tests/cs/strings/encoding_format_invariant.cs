Console.WriteLine(1234.5.ToString("N2", System.Globalization.CultureInfo.InvariantCulture));
Console.WriteLine((1.5).ToString() + " " + 1e6.ToString() + " " + 123456789.0.ToString() + " " + 1e21.ToString() + " " + 1e15.ToString() + " " + 0.000001.ToString());
Console.WriteLine(float.MaxValue.ToString() + " " + double.MaxValue.ToString() + " " + double.MinValue.ToString() + " " + float.Epsilon.ToString());
Console.WriteLine(0.1f.ToString() + " " + (0.1f + 0.2f).ToString() + " " + (0.1 + 0.2).ToString() + " " + (1.0 / 3).ToString() + " " + (1.0f / 3).ToString());
Console.WriteLine(double.NaN + " " + double.PositiveInfinity + " " + double.NegativeInfinity + " " + (-0.0) + " " + (0.0 * -1));
Console.WriteLine(100.0.ToString("R") + " " + 1.23456789012345678.ToString("R") + " " + 0.1.ToString("G17") + " " + 5e-324.ToString("G17"));
Console.WriteLine(decimal.MaxValue + " " + decimal.MinValue + " " + 1.0m + " " + 1.00m + " " + (1.0m / 3));
Console.WriteLine(long.MinValue + " " + ulong.MaxValue + " " + int.MinValue + " " + (-5 % 3) + " " + (5 % -3));
Console.WriteLine(255.ToString("X") + " " + (-1).ToString("X") + " " + 255.ToString("b") + " " + ((byte)5).ToString("D3"));
