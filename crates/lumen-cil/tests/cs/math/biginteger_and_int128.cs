var a = System.Numerics.BigInteger.Pow(2, 100);
Console.WriteLine(a + " " + (a * a) + " " + (a / 3) + " " + (a % 1000) + " " + System.Numerics.BigInteger.Parse("123456789012345678901234567890") * 10);
Console.WriteLine(System.Numerics.BigInteger.GreatestCommonDivisor(48, 18) + " " + (-a).Sign + " " + System.Numerics.BigInteger.Abs(-a).IsEven + " " + (a >> 90) + " " + (System.Numerics.BigInteger)long.MaxValue * 4);
Int128 i = Int128.MaxValue; Console.WriteLine(i + " " + (i + 1 == Int128.MinValue) + " " + (UInt128.MaxValue) + " " + (Int128)long.MaxValue * long.MaxValue);
System.Numerics.BigInteger f = 1; for (int k = 2; k <= 30; k++) f *= k; Console.WriteLine(f);
Console.WriteLine((long)(a >> 70) + " " + (double)a + " " + a.GetBitLength());
