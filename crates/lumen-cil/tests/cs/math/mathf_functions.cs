Console.WriteLine(MathF.Sqrt(2) + " " + MathF.PI + " " + MathF.Sin(1) + " " + MathF.Cos(1) + " " + MathF.Atan2(1, 2) + " " + MathF.Pow(2, 0.5f));
Console.WriteLine(MathF.Floor(-1.5f) + " " + MathF.Ceiling(1.2f) + " " + MathF.Round(2.5f) + " " + MathF.Abs(-3.5f) + " " + MathF.Max(1, 2) + " " + MathF.Exp(1) + " " + MathF.Log(10));
Console.WriteLine((0.1f + 0.2f) + " " + (0.1f + 0.2f == 0.3f) + " " + (float)(0.1 + 0.2) + " " + (double)0.1f + " " + (1f / 3f) + " " + (float)(1.0 / 3));
Console.WriteLine(16777216f + 1f + " " + (16777217 == (int)(float)16777217) + " " + float.Epsilon + " " + float.MaxValue + " " + float.MinValue);
float f = 1.1f; double d = f; Console.WriteLine(d + " " + (float)d + " " + (f * f) + " " + (double)f * f);
Console.WriteLine(MathF.Sign(-2f) + " " + MathF.Truncate(-2.7f) + " " + MathF.Cbrt(8) + " " + MathF.Tanh(0.5f) + " " + MathF.IEEERemainder(7, 4));
Console.WriteLine(BitConverter.SingleToInt32Bits(1.0f) + " " + BitConverter.Int32BitsToSingle(0x40490fdb) + " " + BitConverter.DoubleToInt64Bits(1.0));
