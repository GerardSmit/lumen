var d = new Dictionary<Suit, int> { [Suit.Hearts] = 1, [Suit.Spades] = 2 };
d[Suit.Hearts] += 10;
Console.WriteLine(d[Suit.Hearts] + " " + d.ContainsKey(Suit.Clubs));
var arr = new int[Enum.GetValues<Suit>().Length];
foreach (var s in Enum.GetValues<Suit>()) arr[(int)s] = (int)s * 3;
Console.WriteLine(string.Join(",", arr));
var set = new HashSet<Suit> { Suit.Clubs, Suit.Clubs };
Console.WriteLine(set.Count);
var sorted = new SortedDictionary<Suit, string> { [Suit.Spades] = "s", [Suit.Clubs] = "c", [Suit.Hearts] = "h" };
Console.WriteLine(string.Join(",", sorted.Keys));
enum Suit { Clubs, Hearts, Spades }
