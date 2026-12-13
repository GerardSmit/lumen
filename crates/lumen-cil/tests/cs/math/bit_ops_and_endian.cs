unchecked {
Console.WriteLine(BitConverter.ToString(BitConverter.GetBytes(0x01020304)) + " " + BitConverter.IsLittleEndian);
Console.WriteLine(BitConverter.ToInt32(new byte[] { 1, 0, 0, 0 }, 0) + " " + BitConverter.ToUInt16(new byte[] { 0xFF, 0xFF }, 0) + " " + BitConverter.ToDouble(BitConverter.GetBytes(1.5), 0));
Console.WriteLine(System.Buffers.Binary.BinaryPrimitives.ReverseEndianness(0x01020304) + " " + System.Buffers.Binary.BinaryPrimitives.ReadInt32BigEndian(new byte[] { 0, 0, 1, 0 }));
Console.WriteLine(System.Numerics.BitOperations.Log2(1024) + " " + System.Numerics.BitOperations.IsPow2(64) + " " + System.Numerics.BitOperations.RoundUpToPowerOf2(100) + " " + ulong.PopCount(0xFFUL) + " " + int.LeadingZeroCount(0) + " " + uint.RotateRight(1, 1));
Console.WriteLine((0xDEADBEEF >> 16) + " " + (0xDEADBEEFUL << 8) + " " + (byte)(0xAB << 4) + " " + ((0xAB << 4) & 0xFF) + " " + (-1 >>> 28) + " " + (-1 >> 28));
ulong h = 14695981039346656037; foreach (var ch in "hash") { h ^= ch; h *= 1099511628211; } Console.WriteLine(h);
uint x = 123456789; x ^= x << 13; x ^= x >> 17; x ^= x << 5; Console.WriteLine(x);
}
