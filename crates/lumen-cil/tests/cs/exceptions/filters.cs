static bool Log(string s, bool r) { Console.WriteLine("filter " + s); return r; }
try {
    try { throw new InvalidOperationException("a"); }
    catch (InvalidOperationException e) when (Log("one", false)) { Console.WriteLine("wrong"); }
    catch (InvalidOperationException e) when (Log("two", true)) { Console.WriteLine("two " + e.Message); throw; }
    finally { Console.WriteLine("inner finally"); }
} catch (Exception e) when (Log("outer", e.Message == "a")) { Console.WriteLine("outer caught"); }
int n = 0;
for (int i = 0; i < 4; i++) {
    try { throw new Exception(i.ToString()); } catch (Exception e) when (int.Parse(e.Message) % 2 == 0) { n += 10; } catch { n += 1; }
}
Console.WriteLine(n);
