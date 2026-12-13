using System.Numerics;
Console.WriteLine(Sum<int>(new[] { 1, 2, 3 }));
Console.WriteLine(Sum<double>(new[] { 1.5, 2.5 }));
Console.WriteLine(Sum<Money>(new[] { new Money(5), new Money(7) }));
Console.WriteLine(Money.Zero + " " + (new Money(1) + new Money(2)));
Console.WriteLine(Parse<Money>("12"));
static T Sum<T>(T[] a) where T : IAdditionOperators<T, T, T>, IAdditiveIdentity<T, T> { T r = T.AdditiveIdentity; foreach (var x in a) r = r + x; return r; }
static T Parse<T>(string s) where T : IParsable<T> => T.Parse(s, null);
readonly record struct Money(int V) : IAdditionOperators<Money, Money, Money>, IAdditiveIdentity<Money, Money>, IParsable<Money> {
  public static Money operator +(Money a, Money b) => new(a.V + b.V);
  public static Money AdditiveIdentity => new(0);
  public static Money Zero => AdditiveIdentity;
  public static Money Parse(string s, IFormatProvider? p) => new(int.Parse(s));
  public static bool TryParse(string? s, IFormatProvider? p, out Money r) { r = default; return false; }
}
