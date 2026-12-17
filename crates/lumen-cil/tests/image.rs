//! A bytecode image made by one run lets the next run with the same assemblies skip translating,
//! and changes nothing the program prints. Images of other assemblies, and damaged ones, are
//! refused or harmless.
#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use lumen_cil::metadata::{AsmId, Universe};
use lumen_cil::Runtime;

const SOURCE: &str = r#"
using System;
using System.Collections.Generic;
using System.Text;
using System.Threading.Tasks;

struct Pair { public string Name; public int N; public object Tag; }
interface IAnimal { string Say(int n); }
abstract class Animal : IAnimal {
    public abstract string Say(int n);
    public virtual string Kind() => "animal";
    public virtual T Echo<T>(T v) => v;
}
class Dog : Animal {
    public override string Say(int n) => "woof" + n;
    public override string Kind() => "dog";
    public override T Echo<T>(T v) => default(T) == null ? v : default(T);
}
class Cat : Animal {
    public override string Say(int n) => "meow" + n;
}
class Holder<T> {
    public static int Count;
    public static string Name = typeof(T).Name;
    public List<T> Items = new List<T>();
    public T First;
    public void Add(T v) { Count++; if (Items.Count == 0) First = v; Items.Add(v); }
    public string Describe() => typeof(T).Name + ":" + Items.Count + ":" + Count + ":" + Name;
}
class Late {
    public static readonly string Value = Make();
    static string Make() { P.Log.Append("late;"); return "late-value"; }
}
class Failing {
    public static int X = Throw();
    static int Throw() { throw new InvalidOperationException("cctor"); }
}

static class P {
    public static StringBuilder Log = new StringBuilder();
    static readonly int[] Table = { 3, 1, 4, 1, 5, 9, 2, 6 };
    static readonly long[] Wide = { 1L << 40, -2, 3 };
    static readonly string Text = "text" + 1;
    static int counter;
    static P() { Log.Append("P;"); }

    static ReadOnlySpan<byte> Bytes => new byte[] { 10, 20, 30, 40 };

    static string Generic<T>(T a, T b) {
        var list = new List<T>();
        list.Add(a); list.Add(b);
        return typeof(T).Name + list.Count + (list[0] == null ? "n" : list[0].ToString()) + EqualityComparer<T>.Default.Equals(a, b);
    }
    static string Gen<T>(T v) where T : IComparable<T> => v.CompareTo(v) + typeof(T).FullName;

    static ref int Pick(int[] a, int i) => ref a[i];
    static Pair Make(string s, int n) => new Pair { Name = s, N = n, Tag = n % 2 == 0 ? s : null };
    static string Boxes(int v, long w, Pair p) { object a = v, b = w, c = p; return a.ToString() + b + ((Pair)c).Name + (a is int) + (b is int); }

    static string Arrays() {
        var s = new StringBuilder();
        int[,] grid = new int[2, 3];
        grid[1, 2] = 7;
        int[][] jag = new int[3][];
        jag[1] = new[] { 1, 2 };
        string[] strs = new string[2] { "a", "b" };
        object[] objs = strs;
        Pair[] pairs = new Pair[2];
        pairs[1] = Make("q", 2);
        var bytes = new byte[] { 1, 2, 3 };
        s.Append(grid[1, 2]).Append(jag.Length).Append(jag[1][1]).Append(objs.Length).Append(pairs[1].Name).Append(bytes.Length);
        foreach (int t in Table) s.Append(t);
        s.Append(Wide[0]).Append(Wide[1]);
        var span = Bytes;
        s.Append(span.Length).Append(span[2]);
        try { objs[0] = 5; } catch (ArrayTypeMismatchException) { s.Append("atm"); }
        return s.ToString();
    }

    static string Exceptions(int k) {
        var s = new StringBuilder();
        try {
            try {
                if (k == 0) throw new ArgumentException("arg");
                if (k == 1) throw new InvalidOperationException("op");
                if (k == 2) { int[] a = new int[1]; a[k] = 1; }
                if (k == 3) { object o = "x"; s.Append((int)o); }
                s.Append("none");
            }
            catch (ArgumentException e) when (e.Message == "arg") { s.Append("filtered-arg"); }
            catch (InvalidOperationException e) when (e.Message == "nope") { s.Append("never"); }
            finally { s.Append("-inner"); }
        }
        catch (IndexOutOfRangeException) { s.Append("index"); }
        catch (Exception e) { s.Append(e.GetType().Name); }
        finally { s.Append("-outer"); }
        return s.ToString();
    }

    static async Task<int> Add(int a, int b) { await Task.FromResult(0); return a + b; }
    static async Task<string> Async(int n) {
        int total = 0;
        for (int i = 0; i < n; i++) total += await Add(i, 1);
        try { await Fail(); } catch (InvalidOperationException e) { return "caught" + e.Message + total; }
        return "no" + total;
    }
    static async Task Fail() { await Task.FromResult(1); throw new InvalidOperationException("async"); }

    static string Trace() {
        try { Deep(2); return "none"; }
        catch (Exception e) {
            var lines = e.StackTrace.Split('\n');
            var s = new StringBuilder();
            foreach (var l in lines) { string t = l.Trim(); int at = t.IndexOf(" in "); s.Append(at >= 0 ? t.Substring(0, at) : t).Append('|'); }
            return s.ToString();
        }
    }
    static void Deep(int n) { if (n == 0) throw new Exception("deep"); Deep(n - 1); }

    static string Everything() {
        var s = new StringBuilder();
        var literal = "\ud812\0\udffe";
        if (literal[0] != 0xd812 || literal[1] != 0 || literal[2] != 0xdffe ||
            !ReferenceEquals(literal, string.Intern(literal))) throw new Exception("literal mismatch");
        s.Append(Text).Append(Late.Value).Append(typeof(Holder<int>).Name).Append(typeof(List<string>).FullName).Append('\n');
        s.Append(Generic(1, 2)).Append(Generic("a", "a")).Append(Generic(new Pair(), new Pair { N = 1 }.N == 1 ? new Pair() : default)).Append(Generic(2.5, 1.0)).Append('\n');
        s.Append(Gen(3)).Append(Gen("s")).Append(Gen(1.5f)).Append('\n');
        var hi = new Holder<int>(); hi.Add(4); hi.Add(5);
        var hs = new Holder<string>(); hs.Add("z");
        var ho = new Holder<object>(); ho.Add(hs); ho.Add(null);
        var hp = new Holder<Pair>(); hp.Add(Make("p", 2));
        s.Append(hi.Describe()).Append(hs.Describe()).Append(ho.Describe()).Append(hp.Describe()).Append(hp.First.Name).Append('\n');
        Animal[] zoo = { new Dog(), new Cat() };
        foreach (Animal a in zoo) {
            IAnimal ia = a;
            s.Append(a.Kind()).Append(a.Say(1)).Append(ia.Say(2)).Append(a.Echo(5)).Append(a.Echo("e")).Append(a.Echo<Pair>(Make("g", 4)).Name).Append(' ');
        }
        s.Append('\n');
        Func<int, int> twice = x => x * 2;
        int captured = 10;
        Func<int, int> add = x => x + captured;
        captured = 20;
        Func<string> m = new Dog().Kind;
        Action<StringBuilder> act = sb => sb.Append("act");
        act(s);
        Comparison<int> cmp = (x, y) => y - x;
        var sorted = new List<int> { 3, 1, 2 };
        sorted.Sort(cmp);
        var d = new Dictionary<string, int> { ["a"] = 1, ["b"] = 2 };
        s.Append(twice(4)).Append(add(1)).Append(m()).Append(string.Join(",", sorted)).Append(d["b"]).Append('\n');
        s.Append(Arrays()).Append('\n');
        int[] arr = { 1, 2, 3 };
        Pick(arr, 1) += 40;
        ref int r = ref arr[2]; r *= 3;
        Pair pr = Make("pair", 3);
        s.Append(arr[1]).Append(arr[2]).Append(pr.Name).Append(pr.Tag == null).Append(Boxes(5, 6, pr)).Append('\n');
        for (int k = 0; k < 5; k++) s.Append(Exceptions(k)).Append(' ');
        s.Append('\n');
        s.Append(Async(3).GetAwaiter().GetResult()).Append('\n');
        s.Append(Trace()).Append('\n');
        object thread = System.Threading.Thread.CurrentThread;
        s.Append(thread is System.Threading.Thread).Append(thread.GetHashCode()).Append('\n');
        for (int i = 0; i < 2; i++) {
            try { s.Append(Failing.X); } catch (TypeInitializationException e) { s.Append("tie:" + e.InnerException.Message); }
        }
        counter++;
        s.Append(counter).Append(Log).Append('\n');
        return s.ToString();
    }

    static int Main() {
        // A preloaded assembly can enter a lock before host startup, also
        // when entry and monitor calls are restored from a recorded image.
        var gate = new object();
        lock (gate) {
            if (!System.Threading.Monitor.IsEntered(gate)) return 12;
            if (Environment.CurrentManagedThreadId != System.Threading.Thread.CurrentThread.ManagedThreadId) return 13;
        }
        if (System.Threading.Monitor.IsEntered(gate)) return 14;
        Console.Write(Everything());
        return 0;
    }
}
"#;

fn hash_of(name: &str, salt: u64) -> u64 {
    name.bytes().fold(0xcbf29ce484222325 ^ salt, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

struct Outcome {
    output: String,
    image: Option<Vec<u8>>,
}

enum Mode {
    Plain,
    Record,
    Load(Vec<u8>),
}

/// Runs the program. `salt` is added to the hash of every assembly whose name `salted` accepts.
fn run(dll: &Path, mode: Mode, salted: &dyn Fn(&str) -> bool, salt: u64) -> Result<Outcome, String> {
    let mut universe = Universe::new();
    universe.configure_for(dll);
    let asm = universe.load_file(dll).unwrap();
    // Everything the program can reach, so that each assembly has its hash from the start.
    let mut next = 0;
    while let Some(a) = universe.assemblies().get(next).cloned() {
        for rid in (1..).take_while(|&rid| a.assembly_ref_name(rid).is_some()) {
            universe.assembly_ref(AsmId(next as u32), rid);
        }
        next += 1;
    }
    let mut rt = Runtime::new(universe);
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    rt.capture_output(Box::new(move |s| sink.borrow_mut().push_str(s)));
    let names: Vec<String> = rt.ts.universe.assemblies().iter().map(|a| a.name.clone()).collect();
    for (i, name) in names.iter().enumerate() {
        let s = if salted(name) { salt } else { 0 };
        rt.ts.universe.set_content_hash(AsmId(i as u32), hash_of(name, s));
    }
    let record = !matches!(mode, Mode::Plain);
    if let Mode::Load(bytes) = mode {
        rt.load_image(bytes)?;
    }
    if record {
        rt.record_image();
    }
    let code = rt.run_entry(asm)?;
    assert_eq!(code, 0);
    let image = if record { rt.take_image() } else { None };
    drop(rt);
    let output = out.borrow().clone();
    Ok(Outcome { output, image })
}

fn program() -> Option<(std::path::PathBuf, String, Vec<u8>)> {
    type Recording = (std::path::PathBuf, String, Vec<u8>);
    static PROGRAM: std::sync::OnceLock<Option<Recording>> = std::sync::OnceLock::new();
    PROGRAM.get_or_init(|| {
        let dll = dotnet::build("cil-image", SOURCE)?;
        let a = run(&dll, Mode::Record, &|_| false, 0).unwrap();
        assert!(a.output.contains("late-value") && a.output.contains("caught"), "{}", a.output);
        let image = a.image.expect("a first run records an image");
        assert!(!image.is_empty());
        Some((dll, a.output, image))
    }).clone()
}

#[test]
fn a_run_with_an_image_prints_what_the_recording_run_printed() {
    let Some((dll, expected, image)) = program() else { return };
    let plain = run(&dll, Mode::Plain, &|_| false, 0).unwrap();
    assert_eq!(plain.output, expected, "recording changed the output");

    let b = run(&dll, Mode::Load(image.clone()), &|_| false, 0).unwrap();
    assert_eq!(b.output, expected, "the image changed the output");
    if let Some(second) = b.image {
        assert!(second.len() <= image.len() * 2, "{} bytes again after a run from the image of {}", second.len(), image.len());
    }
}

#[test]
fn an_image_of_other_assemblies_is_not_used_but_runs_right() {
    let Some((dll, expected, image)) = program() else { return };
    let program_only = |n: &str| !n.starts_with("System") && n != "mscorlib";
    let r = run(&dll, Mode::Load(image.clone()), &program_only, 0x1234).unwrap();
    assert_eq!(r.output, expected, "another hash for the program");
    let core = |n: &str| n == "System.Private.CoreLib";
    let r = run(&dll, Mode::Load(image), &core, 0x5678).unwrap();
    assert_eq!(r.output, expected, "another hash for the core library");
}

#[test]
fn damaged_images_are_refused_or_harmless() {
    let Some((dll, expected, image)) = program() else { return };
    let check = |bytes: Vec<u8>, what: String| if let Ok(r) = run(&dll, Mode::Load(bytes), &|_| false, 0) { assert_eq!(r.output, expected, "{what}") };
    let mut cuts: Vec<usize> = (0..image.len().min(256)).collect();
    let mut at = 256;
    while at < image.len() {
        cuts.push(at);
        at += (image.len() / 40).max(1);
    }
    cuts.push(image.len() - 1);
    for len in cuts {
        check(image[..len].to_vec(), format!("truncated to {len} of {}", image.len()));
    }
    for i in 0..image.len().min(16) {
        let mut bytes = image.clone();
        bytes[i] ^= 0xff;
        check(bytes, format!("byte {i} flipped"));
    }
    check(Vec::new(), "empty".into());
    check(vec![0; 64], "zeros".into());
}

#[test]
fn separate_ldtoken_operands_relocate_to_the_loading_runtime() {
    let Some(dll) = dotnet::build("cil-image", r#"
using System;
using System.Reflection;
class Data {
    public static int Number = 11;
    public static int Add(int n) => Number + n;
}
unsafe class Tokens {
    static RuntimeFieldHandle Field() => typeof(Data).GetField("Number").FieldHandle;
    static RuntimeMethodHandle Method() => typeof(Data).GetMethod("Add").MethodHandle;
    static RuntimeTypeHandle Owner() => typeof(Data).TypeHandle;
    static int GetTypeFromHandle(RuntimeTypeHandle t) => t.Equals(typeof(Data).TypeHandle) ? 72 : -1;
    static int Shadow() => GetTypeFromHandle(typeof(Data).TypeHandle);
    static int Main() {
        var t = Owner();
        var m = Method();
        var f = Field();
        GC.Collect();
        if (Type.GetTypeFromHandle(t) != typeof(Data) || Shadow() != 72) return 1;
        var method = MethodBase.GetMethodFromHandle(m);
        var field = FieldInfo.GetFieldFromHandle(f);
        if (method.DeclaringType != typeof(Data) || field.DeclaringType != typeof(Data)) return 2;
        if (method.Name != "Add" || field.Name != "Number" || (int)field.GetValue(null) != 11) return 3;
        if ((int)method.Invoke(null, new object[]{ 7 }) != 18) return 4;
        var callback = typeof(delegate* unmanaged[Cdecl]<int*, int, int>);
        var nested = typeof(delegate*<delegate* unmanaged[Stdcall]<int*, int, int>, ref Data, void>);
        var parameters = nested.GetFunctionPointerParameterTypes();
        if (parameters.Length != 2 || parameters[0] != callback || parameters[1] != typeof(Data).MakeByRefType()) return 5;
        if (!callback.IsUnmanagedFunctionPointer || nested.IsUnmanagedFunctionPointer) return 6;
        if (nested.GetFunctionPointerReturnType() != typeof(void)) return 7;
        Console.Write("ok");
        return 0;
    }
}
"#) else { return };
    let mut fx = il::Fixture::new(&dll);
    let data = fx.asm.find_type("", "Data").unwrap();
    let mut fields = fx.asm.type_fields(data);
    let field = fields.next().unwrap();
    assert!(fields.next().is_none());
    let owner = (0x0200_0000 | data).to_le_bytes();
    for (name, token) in [
        ("Field", (0x0400_0000 | field).to_le_bytes()),
        ("Method", fx.token("Data", "Add")),
        ("Owner", owner),
        ("Shadow", owner),
    ] {
        let mut code = vec![0xd0]; // ldtoken
        code.extend(token);
        if name == "Shadow" {
            code.push(0x28); // call a user method with the same name as the CoreLib operation
            code.extend(fx.token("Tokens", "GetTypeFromHandle"));
        }
        code.push(0x2a);
        fx.replace("Tokens", name, &code);
    }
    let dll = fx.save("token-operands");
    dotnet::assert_reference(&dll);
    let first = run(&dll, Mode::Record, &|_| false, 0).unwrap();
    assert_eq!(first.output, "ok");
    let image = first.image.expect("record the handle constants");
    assert!(!image.is_empty());
    let replay = run(&dll, Mode::Load(image), &|_| false, 0).unwrap();
    assert_eq!(replay.output, first.output);
}
