Console.WriteLine(K.C + " " + K.R + " " + K.S + " " + K.E);
Console.WriteLine(K.Arr.Length + " " + K.Name);
Console.WriteLine(int.MaxValue + " " + long.MinValue + " " + double.Epsilon + " " + float.MaxValue);
Console.WriteLine(K.D + " " + K.Ch + " " + K.B);
static class K {
  public const int C = 10;
  public static readonly int R = C * 2;
  public static readonly string S = "s" + C;
  public const string Name = "k" + "n";
  public const double D = 1.0 / 3;
  public const char Ch = 'x';
  public const bool B = C > 5;
  public static readonly int[] Arr = new int[C];
  public enum Kind { A } public static readonly Kind E = Kind.A;
}
