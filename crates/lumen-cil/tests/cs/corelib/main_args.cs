using System;

class Program
{
    static void Main(string[] args)
    {
        Console.WriteLine(args == null);
        Console.WriteLine(args.Length);
        Console.WriteLine(args.GetType());
    }
}
