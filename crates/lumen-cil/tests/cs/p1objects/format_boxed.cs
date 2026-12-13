using System;
using System.Collections.Generic;
var l = new List<string> { "banana", "Apple", "cherry", "apple", "Banana" };
l.Sort(StringComparer.Ordinal); Console.WriteLine(string.Join(",", l));
// 1209929847
