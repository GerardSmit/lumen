Console.WriteLine(unchecked((E1)300) + " " + (byte)E1.B + " " + (long)E2.Big + " " + (int)E3.Neg + " " + (uint)E4.High);
Console.WriteLine(E2.Big.GetType().GetEnumUnderlyingType().Name);
Console.WriteLine(Enum.GetUnderlyingType(typeof(E3)).Name + Enum.GetUnderlyingType(typeof(E4)).Name);
E3 e = E3.Neg; e++;
Console.WriteLine(e + " " + (int)e);
Console.WriteLine(unchecked((E1)(byte)(E1.B + 255)));
enum E1 : byte { A, B = 200 }
enum E2 : long { Small = 1, Big = 1L << 40 }
enum E3 : sbyte { Neg = -1, Zero }
enum E4 : uint { Low, High = uint.MaxValue }
