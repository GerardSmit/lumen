Console.WriteLine(double.Parse("0.1") + " " + double.Parse("1E-5") + " " + double.Parse("123456789012345678") + " " + double.Parse("4.9e-324") + " " + double.Parse("1e309"));
Console.WriteLine(float.Parse("3.4028235e38") + " " + float.Parse("1e-46") + " " + float.Parse("16777217"));
Console.WriteLine(1e5 + " " + 1e14 + " " + 1e15 + " " + 1e16 + " " + 123456789012345.0 + " " + 0.0001 + " " + 0.00001 + " " + 1.5e-5);
Console.WriteLine(1e5f + " " + 1e7f + " " + 1e8f + " " + 123456789f + " " + 0.0001f + " " + 0.00001f);
Console.WriteLine(2.5.ToString("F0") + " " + 3.5.ToString("F0") + " " + 0.125.ToString("F2") + " " + 0.135.ToString("F2") + " " + 1234.5678.ToString("N1") + " " + (-0.0).ToString("F1") + " " + 1e-10.ToString("F3"));
Console.WriteLine(12345.6789.ToString("E2") + " " + 0.00012345.ToString("0.###e+0") + " " + 255.ToString("#,0") + " " + 1234567.89.ToString("#,##0.0") + " " + 0.5.ToString("P0") + " " + 42.ToString("000.00"));
Console.WriteLine(double.TryParse("1,5", out var r1) + " " + r1 + " " + double.TryParse("1_0", out var r2) + " " + double.TryParse(" 2 ", out var r3) + " " + r3);
