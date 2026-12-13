Console.WriteLine("tab\there \"q\" back\\slash \u0041 \x41 \0".Length);
Console.WriteLine(@"C:\dir\file ""x""");
var raw = """
    line one
      indented "quoted"
    line three
    """;
Console.WriteLine(raw);
int v = 5;
Console.WriteLine($$"""val={{v}} {braces}""");
Console.WriteLine($$"""{"a": {{v}}}""");
Console.WriteLine("a\u00e9".Length + " " + "\U0001F600".Length);
Console.WriteLine("multi\nline".Split('\n')[1]);
Console.WriteLine('\'' + "" + '\\' + '\x41');
