var inv = new Inventory(4);
Console.WriteLine(inv.Add(new Item("sword", 1, 5)) + " " + inv.Add(new Item("potion", 3, 1)) + " " + inv.Add(new Item("potion", 4, 1)) + " " + inv.Add(new Item("shield", 1, 9)));
Console.WriteLine(inv.Add(new Item("bow", 1, 3)) + " " + inv.Add(new Item("gem", 1, 1)));
Console.WriteLine(string.Join(", ", inv.Slots.Where(s => s != null).Select(s => $"{s!.Name}x{s.Count}")));
Console.WriteLine(inv.Remove("potion", 5) + " " + inv.Remove("potion", 5) + " " + inv.Count("potion") + " " + inv.Weight);
class Item(string n, int c, int w) { public string Name = n; public int Count = c; public int Weight = w; }
class Inventory(int size) { public Item?[] Slots = new Item?[size];
  public bool Add(Item i) { foreach (var s in Slots) if (s != null && s.Name == i.Name) { s.Count += i.Count; return true; } for (int k = 0; k < Slots.Length; k++) if (Slots[k] == null) { Slots[k] = new Item(i.Name, i.Count, i.Weight); return true; } return false; }
  public bool Remove(string n, int c) { for (int k = 0; k < Slots.Length; k++) { var s = Slots[k]; if (s?.Name == n) { if (s.Count < c) return false; s.Count -= c; if (s.Count == 0) Slots[k] = null; return true; } } return false; }
  public int Count(string n) => Slots.Where(s => s?.Name == n).Sum(s => s!.Count);
  public int Weight => Slots.Where(s => s != null).Sum(s => s!.Count * s.Weight); }
