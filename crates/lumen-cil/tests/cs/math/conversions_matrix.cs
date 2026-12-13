unchecked {
double d = 3.99; float f = -3.99f; long l = 5_000_000_000; int i = -1; uint u = uint.MaxValue; byte b = 200; sbyte sb = -100; char c = 'A'; short sh = -2;
Console.WriteLine((int)d + " " + (int)f + " " + (int)l + " " + (uint)i + " " + (int)u + " " + (sbyte)b + " " + (byte)sb + " " + (int)c + " " + (ushort)sh);
Console.WriteLine((long)u + " " + (ulong)i + " " + (ulong)(long)i + " " + (float)l + " " + (double)u + " " + (float)u + " " + (double)(float)0.1);
Console.WriteLine((byte)(b + b) + " " + (b + b) + " " + (sbyte)(sb - 100) + " " + (short)(sh * 20000) + " " + (char)(c + 1) + " " + (c + 1));
long big = long.MaxValue; Console.WriteLine((double)big + " " + (float)big + " " + (ulong)(double)big + " " + (long)(double)big);
Console.WriteLine((int)(float)int.MaxValue + " " + (int)(double)int.MaxValue + " " + (decimal)int.MinValue + " " + (ulong)ulong.MaxValue + " " + (double)ulong.MaxValue);
Console.WriteLine(unchecked((int)(long)uint.MaxValue) + " " + (short)(int)65535 + " " + (uint)(int)-5 + " " + (ulong)(uint)-5);
Console.WriteLine(Convert.ToByte(255) + " " + Convert.ToInt32(3.5) + " " + Convert.ToInt32(4.5) + " " + Convert.ToInt64("123") + " " + Convert.ToBoolean(5) + " " + Convert.ToChar(97) + " " + Convert.ToDouble(true));
}
