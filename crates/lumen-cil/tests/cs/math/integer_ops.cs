unchecked {
Console.WriteLine(7 / 2 + " " + -7 / 2 + " " + 7 % 3 + " " + -7 % 3 + " " + 7 % -3 + " " + Math.DivRem(17, 5));
Console.WriteLine(int.MaxValue + 1 + " " + (int.MinValue - 1) + " " + (uint.MaxValue + 1) + " " + (byte)(255 + 1) + " " + (sbyte)128);
Console.WriteLine((1 << 31) + " " + (1 << 32) + " " + (1L << 63) + " " + (-8 >> 1) + " " + (-8 >>> 1) + " " + (0xF0 >> 4) + " " + (1 << -1));
Console.WriteLine((5 & 3) + " " + (5 | 3) + " " + (5 ^ 3) + " " + ~5 + " " + ~0u);
Console.WriteLine(Math.Abs(-5) + " " + Math.Sign(-3) + " " + Math.Max(3, 9) + " " + Math.Min(3, 9) + " " + Math.Clamp(15, 0, 10) + " " + Math.BigMul(int.MaxValue, 2));
Console.WriteLine(long.MaxValue / -1 + " " + (long.MinValue + 1) / -1 + " " + ulong.MaxValue / 3);
Console.WriteLine((short)40000 + " " + (ushort)70000 + " " + (byte)-1 + " " + (char)65601 + " " + (int)(uint)4000000000);
Console.WriteLine(10.CompareTo(5) + " " + Math.Pow(2, 10) + " " + (int)Math.Pow(3, 4) + " " + checked(2 * 3));
int x = 5; x += x++ + ++x; Console.WriteLine(x);
int y = 10; y <<= 2; y %= 7; y ^= 0xF; Console.WriteLine(y);
}
