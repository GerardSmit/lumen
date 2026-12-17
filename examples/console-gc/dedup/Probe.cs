public static class Probe
{
    public static int Twice(int x) => unchecked(x + x);
    public static int Again(int x) => unchecked(x + x);
    public static int Different(int x) => unchecked(x + x + 1);
    public static int DropMe(int x) => x ^ 0x12345678;
    public static int Mask(int x) => x ^ 0x13579bdf;
    public static int Bias(int x) => unchecked(x + 0x13579bdf);
    public static double Echo(double x) => x;
    public static int MixA(int x) => unchecked(((x ^ 123) * 31 + 19) ^ (x >> 3));
    public static int MixB(int x) => unchecked(((x ^ 123) * 31 + 19) ^ (x >> 3));
    public static int MixC(int x) => unchecked(((x ^ 123) * 31 + 20) ^ (x >> 3));

    // Keep an unmistakable marker in the assembly but outside the exported graph.
    public static string UnreachableMetadataMarker() => "unused-string-82739";

    private sealed class A {}
    private sealed class B {}
    private static double Shared<T>(double x) => x + x;
    public static double First(double x) => Shared<A>(x);
    public static double Second(double x) => Shared<B>(x);
    public static double Control(double x) => Shared<double>(x);

    public static int Describe(int i) => typeof(A).Name.Length + typeof(B).Name.Length + i;
}

public static class Tables
{
    private static readonly int[] Left = { 17, 128, 293, 4104 };
    private static readonly int[] Right = { 17, 128, 293, 4104 };
    public static int Lookup(int i) => Left[i & 3] + Right[(i + 1) & 3];
}
