decimal a = 1.1m, b = 2.2m;
Console.WriteLine(a + b + " " + (a + b == 3.3m) + " " + a * b + " " + b / a + " " + 10m / 3 + " " + 1m / 3 * 3);
Console.WriteLine(decimal.Round(2.5m) + " " + decimal.Round(3.5m) + " " + decimal.Round(2.345m, 2) + " " + Math.Round(2.345m, 2, MidpointRounding.AwayFromZero) + " " + decimal.Floor(-1.5m) + " " + decimal.Ceiling(-1.5m) + " " + decimal.Truncate(-1.9m));
Console.WriteLine(decimal.MaxValue + " " + decimal.MinValue + " " + decimal.One + " " + decimal.MinusOne + " " + decimal.Zero);
Console.WriteLine(1.50m + " " + 1.5m + " " + (1.50m == 1.5m) + " " + 100m + " " + 0.000001m + " " + 123456789.123456789m);
Console.WriteLine((int)3.9m + " " + (decimal)3.9 + " " + (double)3.9m + " " + (decimal)1e10 + " " + (long)-3.9m + " " + (decimal)0.1f);
decimal mx = decimal.MaxValue, zero = decimal.Zero;
try { _ = mx + 1m; } catch (OverflowException) { Console.WriteLine("ovf"); }
try { _ = 1m / zero; } catch (DivideByZeroException) { Console.WriteLine("dbz"); }
Console.WriteLine(decimal.Parse("12.340") + " " + decimal.GetBits(1.5m).Length + " " + (-1.5m).ToString() + " " + 7m % 3m + " " + decimal.Negate(5m) + " " + decimal.Abs(-2.50m));
