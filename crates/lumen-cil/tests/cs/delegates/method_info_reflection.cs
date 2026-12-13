using System; using System.Reflection; using System.Collections.Generic;
Func<int, int> sq = x => x * x;
Console.WriteLine(sq.Method.Name.Contains("Main") + " " + sq.Method.ReturnType + " " + sq.Method.GetParameters().Length);
Action<string> act = Console.WriteLine;
Console.WriteLine(act.Method.Name + " " + act.Method.DeclaringType + " " + act.Method.IsStatic);
var inc = typeof(Holder).GetMethod("Inc")!;
Console.WriteLine(inc + " | " + inc.Name + " " + inc.IsStatic + " " + inc.IsPublic + " " + inc.GetParameters()[0].Name + ":" + inc.GetParameters()[0].ParameterType);
Console.WriteLine(inc.Invoke(null, new object[] { 41 }));
var g = Delegate.CreateDelegate(typeof(Func<int, int>), inc) as Func<int, int>;
Console.WriteLine(g!(9));
var h = new Holder { V = 5 };
var add = typeof(Holder).GetMethod("Add")!;
Console.WriteLine(add.Invoke(h, new object[] { 3 }) + " " + add.ReturnType);
var d2 = (Func<int, int>)Delegate.CreateDelegate(typeof(Func<int, int>), h, add);
Console.WriteLine(d2(10));
Console.WriteLine(typeof(Holder).GetMethods(BindingFlags.Public | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly).Length);
Console.WriteLine(typeof(Holder).GetMethod("Nope") == null);
try { add.Invoke(h, new object[] { 1, 2 }); } catch (TargetParameterCountException) { Console.WriteLine("count"); }
try { typeof(Holder).GetMethod("Boom")!.Invoke(null, null); } catch (TargetInvocationException e) { Console.WriteLine("tie " + e.InnerException!.Message); }
try { throw new InvalidOperationException("x"); } catch (Exception e) { Console.WriteLine(e.TargetSite!.Name); }
Console.WriteLine(ReferenceEquals(inc, typeof(Holder).GetMethod("Inc")));
class Holder { public int V; public static int Inc(int x) => x + 1; public int Add(int y) => V + y; public static void Boom() => throw new Exception("bang"); }
