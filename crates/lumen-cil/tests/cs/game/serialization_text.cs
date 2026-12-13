var e = new Ent { Id = 7, Name = "orc", Pos = (1.5f, -2f), Tags = { "a", "b" } };
var s = e.Save(); Console.WriteLine(s);
var back = Ent.Load(s); Console.WriteLine(back.Id + " " + back.Name + " " + back.Pos + " " + string.Join("+", back.Tags) + " " + (back.Save() == s));
class Ent { public int Id; public string Name = ""; public (float, float) Pos; public List<string> Tags = new();
  public string Save() => $"{Id};{Name};{Pos.Item1.ToString(System.Globalization.CultureInfo.InvariantCulture)},{Pos.Item2.ToString(System.Globalization.CultureInfo.InvariantCulture)};{string.Join("|", Tags)}";
  public static Ent Load(string s) { var p = s.Split(';'); var xy = p[2].Split(','); var e = new Ent { Id = int.Parse(p[0]), Name = p[1], Pos = (float.Parse(xy[0], System.Globalization.CultureInfo.InvariantCulture), float.Parse(xy[1], System.Globalization.CultureInfo.InvariantCulture)) }; e.Tags.AddRange(p[3].Split('|')); return e; } }
