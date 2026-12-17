//! Regressions for dispatch and generic storage seen in dotnet/runtime.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::metadata::{assembly::parse_method_sig, resolve::framework_dir, AsmId, SigType, Universe};
use lumen_cil::types::{Prim, TypeKind, TypeSystem};
use lumen_cil::{extops, generics::GenericArgs, translate::translate_in, Runtime};
use lumen_vm::bytecode::Op;
use std::path::Path;
use std::time::Duration;

#[test]
fn metadata_distinguishes_array_bounds_and_preserves_vararg_tails() {
    let ts = TypeSystem::new(Universe::new());
    // int M(int[0...,0...]) and int M(int[1...,0...]) have the same rank,
    // but only the former can override the ordinary zero-based declaration.
    let shape = |first| {
        let sig = parse_method_sig(&[0, 1, 8, 0x14, 8, 2, 0, 2, first, 0]).unwrap();
        ts.canon(AsmId(0), &sig.params[0])
    };
    assert_ne!(shape(0), shape(2));
    let call = parse_method_sig(&[5, 3, 8, 8, 0x41, 0x0e, 0x0a]).unwrap();
    assert!(call.vararg);
    assert_eq!(call.params, [SigType::I4]);
    assert_eq!(call.vararg_params, [SigType::String, SigType::I8]);
}

#[test]
fn arrays_have_variant_interfaces_without_changing_class_variance() {
    let Some(dir) = framework_dir(Path::new("app.dll")) else { return };
    let mut universe = Universe::new();
    universe.add_search_dir(dir);
    let mut ts = TypeSystem::new(universe);
    let mut array = |p| {
        let t = ts.prim_type(p).unwrap();
        ts.array_type(t, 0).unwrap()
    };
    let bytes = array(Prim::U1);
    let signed = array(Prim::I1);
    let bools = array(Prim::Bool);
    let shorts = array(Prim::U2);
    let chars = array(Prim::Char);
    assert!(ts.is_assignable(bytes, signed));
    assert!(!ts.is_assignable(bools, bytes));
    assert!(!ts.is_assignable(chars, shorts));
    let string = ts.type_named("System", "String").unwrap();
    let object = ts.type_named("System", "Object").unwrap();
    let strings = ts.array_type(string, 0).unwrap();
    let rank_one = ts.array_type(string, 1).unwrap();
    assert!(ts.is_assignable(strings, rank_one));
    assert!(!ts.is_assignable(rank_one, strings));
    let list = ts.type_named("System.Collections.Generic", "List`1").unwrap();
    let ilist = ts.type_named("System.Collections.Generic", "IList`1").unwrap();
    let string_list = ts.instantiate_type(list, &[string]).unwrap();
    let objects = ts.instantiate_type(ilist, &[object]).unwrap();
    assert!(ts.is_assignable(strings, objects));
    assert!(!ts.is_assignable(string_list, objects));
    let enumerable = ts.type_named("System.Collections.Generic", "IEnumerable`1").unwrap();
    let sequence = ts.instantiate_type(enumerable, &[object]).unwrap();
    let get = ts.ty(sequence).methods.iter().copied().find(|&m| ts.method(m).name == "GetEnumerator").unwrap();
    let body = ts.virtual_target(strings, get).unwrap();
    assert_eq!(ts.method_inst(body).unwrap().args.method, [object]);
    let pointer = ts.derived_type(TypeKind::Pointer, object).unwrap();
    let pointers = ts.array_type(pointer, 0).unwrap();
    ts.ensure_dispatch(pointers).unwrap();
    assert!(ts.ty(pointers).interfaces.is_empty());
}

#[test]
fn integral_enum_comparers_keep_signedness_and_do_not_box() {
    let Some(dll) = dotnet::build(
        "cil-runtime-dispatch",
        r#"
using System;
using System.Collections.Generic;
enum S8 : sbyte { A = -128, B = 127 }
enum U8 : byte { A = 0, B = 255 }
enum S16 : short { A = -32768, B = 32767 }
enum U16 : ushort { A = 0, B = 65535 }
enum S32 : int { A = int.MinValue, B = int.MaxValue }
enum U32 : uint { A = 1, B = uint.MaxValue }
enum S64 : long { A = long.MinValue, B = long.MaxValue }
enum U64 : ulong { A = 1, B = ulong.MaxValue }
class Open<T> where T : Enum { }
struct Swapped<T,U> : IEquatable<Swapped<U,T>> {
    public bool Equals(Swapped<U,T> other) => false;
}
class Program {
    static bool Check<T>(T a, T b, int difference) where T : struct, Enum {
        var eq = EqualityComparer<T>.Default;
        var cmp = Comparer<T>.Default;
        return eq.Equals(a, a) && !eq.Equals(a, b)
            && cmp.Compare(a, b) == difference && cmp.Compare(b, a) == -difference
            && cmp.Compare(b, b) == 0;
    }
    static bool Same<T,U>() => EqualityComparer<Swapped<T,U>>.Default.Equals(default, default);
    static int Main() {
        if (!Check(S8.A, S8.B, -255) || !Check(U8.A, U8.B, -255)) return 1;
        if (!Check(S16.A, S16.B, -65535) || !Check(U16.A, U16.B, -65535)) return 2;
        if (!Check(S32.A, S32.B, -1) || !Check(U32.A, U32.B, -1)) return 3;
        if (!Check(S64.A, S64.B, -1) || !Check(U64.A, U64.B, -1)) return 4;
        if (Type.GetTypeCode(typeof(Open<>).GetGenericArguments()[0]) != TypeCode.Object) return 5;
        if (Type.GetTypeCode(typeof(U64)) != TypeCode.UInt64 || Type.GetTypeCode(typeof(S8)) != TypeCode.SByte) return 6;
        if (!Same<string, object>() || Same<string, string>()) return 7;
        return 0;
    }
}
"#,
    ) else {
        return;
    };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut rt = Runtime::new(universe);
    for enum_name in ["S8", "U8", "S16", "U16", "S32", "U32", "S64", "U64"] {
        let def = rt.ts.universe.find_in(asm, "", enum_name).unwrap();
        let t = rt.ts.type_from_def(def).unwrap();
        for (ty, name) in [("EnumComparer`1", "Compare"), ("EnumEqualityComparer`1", "Equals")] {
            let comparer = rt.ts.type_named("System.Collections.Generic", ty).unwrap();
            let owner = rt.ts.instantiate_type(comparer, &[t]).unwrap();
            let method = rt.ts.ty(owner).methods.iter().copied().find(|&m| {
                let d = rt.ts.method(m);
                d.name == name && d.sig().params.len() == 2
            }).unwrap();
            let p = translate_in(&mut rt, method, GenericArgs { class: vec![t], method: vec![] }).unwrap();
            for op in [extops::BOX, extops::BOXV, Op::Call as u8] {
                assert!(!p.insns().any(|(_, i)| i.opcode() == op), "{ty}<{enum_name}> still uses {op}: {}", p.disassemble());
            }
        }
    }
    for &mode in dotnet::ENTRY_MODES {
        let result = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(result.code, 0, "{mode}: {} {}", result.stdout, result.stderr);
    }
}

#[test]
fn virtual_slots_and_shared_statics_keep_their_declaring_context() {
    let Some(dll) = dotnet::build(
        "cil-runtime-dispatch",
        r#"
using System;
using System.Runtime.CompilerServices;

interface IApply<T> { T Apply<U>(U value, out U copy); }
delegate int Copy(int value, out int copy);
class Root<T> : IApply<T> {
    public virtual T Apply<U>(U value, out U copy) { copy = value; return default; }
    public virtual int Score() => 1;
}
class First : Root<int> {
    public override int Apply<U>(U value, out U copy) { copy = value; return 2; }
    public override int Score() => 2;
}
class Shadow : First {
    public new virtual int Score() => 3;
    public new virtual int Apply<U>(U value, out U copy) { copy = value; return 3; }
}
sealed class Fourth : Shadow {
    public override int Score() => 4;
    public override int Apply<U>(U value, out U copy) { copy = value; return 4; }
}
class Explicit : IApply<int> {
    int IApply<int>.Apply<U>(U value, out U copy) { copy = value; return 5; }
    public int Apply<U>(U value, out U copy) { copy = value; return -1; }
}
struct Counter : IApply<int> {
    public int Count;
    public int Bump(int n) { GC.Collect(); return Count += n; }
    public int Apply<U>(U value, out U copy) { copy = value; return ++Count; }
}
interface IRead<out T> { T Get<U>(); }
class Reader : IRead<string> { public string Get<U>() => "result"; }
interface IDescribe { Type Describe<T>(); }
struct Descriptor : IDescribe { public Type Describe<T>() => typeof(T); }
interface IValue {
    static virtual int Number() => 11;
    int Read() => 12;
}
interface ISpecial : IValue {
    static int IValue.Number() => 21;
    int IValue.Read() => 22;
}
class Ordinary : IValue { }
class Special : Ordinary, ISpecial { }

// Closing T over int must not remap either overload onto the other slot.
interface ISelect<T> { int Pick(T value); }
class Overloads<T> {
    public virtual int Select(int value) => 1;
    public virtual int Select(T value) => 2;
    public int Invoke(T value) => 10 * Select(0) + Select(value);
}
class Closed<T> : Overloads<T>, ISelect<T> {
    public override int Select(T value) => 3;
    public virtual int Pick(int value) => 4;
    public virtual int Pick(T value) => 5;
}

class Factory<T> { public U New<U>() where U : T, new() => new U(); }
class Private : Ordinary { private Private() { } }
abstract class Abstract : Ordinary { public Abstract() { } }

static class Cell<T> {
    public static T Data;
    public static int Count = 1;
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static void Read(out T result) { result = Data; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static void Write(T value) { Data = value; Count *= 3; }
    public static ref T Address() => ref Data;
}

class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Func<int, int> MakeCounter(int n) {
        var c = new Counter { Count = n };
        return c.Bump;
    }
    static int Effects;
    static int Extra() { Effects++; return 42; }
    static int Fixed(int value, __arglist) => value * 2;
    static int Constrained<T>(ref T item) where T : IApply<int> => item.Apply<int>(9, out _);
    static Type Describe<T, U>(ref T item) where T : IDescribe where U : class => item.Describe<U>();
    static int Number<T>() where T : IValue => T.Number();
    static T Grid<T>(T value) {
        var a = new T[2, 3];
        a[1, 2] = value;
        return a[1, 2];
    }
    static int Main() {
        Fourth fourth = new Fourth();
        Root<int> root = fourth;
        Shadow shadow = fourth;
        if (root.Score() != 2 || shadow.Score() != 4) return 1;
        IApply<int> apply = fourth;
        Copy run = apply.Apply<int>;
        if (run(7, out int a) != 2 || a != 7) return 2;
        if (root.Apply<string>("t", out string text) != 2 || text != "t") return 3;
        if (shadow.Apply<int>(4, out _) != 4) return 4;
        apply = new Explicit();
        run = apply.Apply<int>;
        if (run(8, out a) != 5 || a != 8) return 5;

        Counter counter = default;
        if (Constrained(ref counter) != 1 || counter.Count != 1) return 6;
        apply = counter;
        if (apply.Apply<int>(9, out a) != 2 || a != 9) return 7;
        run = apply.Apply<int>;
        if (run(10, out a) != 3 || a != 10 || counter.Count != 1) return 8;
        IRead<object> reader = new Reader();
        if ((string)reader.Get<int>() != "result") return 9;

        ref string alias = ref Cell<string>.Address();
        ref int count = ref Cell<string>.Count;
        alias = "first";
        Cell<string>.Read(out string copy);
        if (copy != "first") return 10;
        Cell<string>.Write("second");
        Cell<object>.Write("other");
        if (alias != "second" || count != 3 || (string)Cell<object>.Data != "other") return 11;
        count = 7;
        Cell<string>.Write("third");
        if (count != 21 || alias != "third" || Cell<object>.Count != 3) return 12;

        if (Grid(31) != 31 || Grid("value") != "value") return 13;
        if (Fixed(13, __arglist(Extra(), "tail", 17L)) != 26 || Effects != 1) return 14;
        var desc = new Descriptor();
        if (Describe<Descriptor, string>(ref desc) != typeof(string)) return 15;
        if (Describe<Descriptor, object>(ref desc) != typeof(object)) return 16;
        IValue first = new Ordinary(), second = new Special();
        if (first.Read() != 12 || second.Read() != 22) return 17;
        if (Number<Ordinary>() != 11 || Number<Special>() != 21) return 18;
        var closed = new Closed<int>();
        if (closed.Invoke(0) != 13 || ((ISelect<int>)closed).Pick(0) != 5) return 19;
        if (MakeCounter(10)(3) != 13) return 20;
        var countUp = MakeCounter(5);
        if (countUp(2) != 7 || countUp(4) != 11) return 21;
        return 0;
    }
}
"#,
    ) else {
        return;
    };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut ts = TypeSystem::new(universe);
    let mut ty = |name| {
        let def = ts.universe.find_in(asm, "", name).unwrap();
        ts.type_from_def(def).unwrap()
    };
    let base = ty("Ordinary");
    let derived = ty("Special");
    let private = ty("Private");
    let abstract_type = ty("Abstract");
    let factory = ty("Factory`1");
    let pointer = ts.derived_type(TypeKind::Pointer, base).unwrap();
    assert!(ts.check_constraints(factory, &[pointer]).is_err());
    let owner = ts.instantiate_type(factory, &[base]).unwrap();
    let new = ts.ty(owner).methods.iter().copied().find(|&m| ts.method(m).name == "New").unwrap();
    assert!(ts.check_method_constraints(new, &[derived]).is_ok());
    assert!(ts.check_method_constraints(new, &[private]).is_err());
    assert!(ts.check_method_constraints(new, &[abstract_type]).is_err());
    let object = ts.type_named("System", "Object").unwrap();
    assert!(ts.check_method_constraints(new, &[object]).is_err());
    for &mode in dotnet::MODES {
        let result = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(result.code, 0, "{mode}: {} {}", result.stdout, result.stderr);
    }
}
