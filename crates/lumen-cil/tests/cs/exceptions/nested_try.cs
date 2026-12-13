try {
    try { try { throw new ArgumentException("inner"); } finally { Console.WriteLine("f1"); } }
    catch (ArgumentException e) { Console.WriteLine("c1 " + e.Message); throw new InvalidOperationException("wrapped", e); }
    finally { Console.WriteLine("f2"); }
} catch (InvalidOperationException e) {
    Console.WriteLine(e.Message + " <- " + e.InnerException!.Message);
}
try { try { throw new Exception("a"); } catch { throw; } } catch (Exception e) { Console.WriteLine("rethrown " + e.Message); }
try { try { throw new Exception("a"); } finally { try { throw new Exception("b"); } catch (Exception e) { Console.WriteLine("swallowed " + e.Message); } } } catch (Exception e) { Console.WriteLine("final " + e.Message); }
