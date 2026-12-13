var p = Perm.Read | Perm.Write;
Console.WriteLine(p + " " + (int)p);
Console.WriteLine(p.HasFlag(Perm.Read) + " " + p.HasFlag(Perm.Exec) + " " + ((p & Perm.Write) != 0));
p |= Perm.Exec; p &= ~Perm.Read;
Console.WriteLine(p);
Console.WriteLine((Perm)0 + " " + (Perm)8 + " " + (Perm)9);
Console.WriteLine(p ^ Perm.Exec);
Console.WriteLine(Perm.All);
Console.WriteLine(Enum.Parse<Perm>("Read, Exec"));
Console.WriteLine(Perm.Write.ToString("D") + " " + (Perm.Read | Perm.Exec).ToString("X"));
[Flags] enum Perm : byte { None = 0, Read = 1, Write = 2, Exec = 4, All = Read | Write | Exec }
