//! Exercise real extern declarations. The reference process and every
//! supported execution tier must reach the same success exit code.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn check(text: &str, reference: bool) {
    let Some(dll) = dotnet::build("cil-runtime-accessors", text) else { return };
    if reference {
        dotnet::assert_reference(&dll);
    }
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}\n{}", run.stdout, run.stderr);
    }
}

#[test]
fn constructors_virtuals_and_interior_references() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

class Base {
    private static int Total;
    private readonly string label;
    static Base() { Total = 71; }
    private Base(string s) { label = s; }
    protected Base() : this("default") {}
    protected virtual int Read() => 3;
    private string Label => label;
}
class Derived : Base {
    protected override int Read() => 5;
}
struct Record {
    private string name;
    private Record(string value) => name = value;
    private void Set(string value) => name = value;
    public string Name => name;
}
class Program {
    [UnsafeAccessor(UnsafeAccessorKind.Constructor, Name = "")]
    static extern Base Create(string s);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = ".ctor")]
    static extern void Initialize(Base b, string s);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "get_Label")]
    static extern string Label(Base b);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern int Read(Base b);
    [UnsafeAccessor(UnsafeAccessorKind.StaticField)]
    static extern ref int Total(Base? b);
    [UnsafeAccessor(UnsafeAccessorKind.Field, Name = "label")]
    static extern ref readonly string GetLabel(Base b);
    [UnsafeAccessor(UnsafeAccessorKind.StaticField, Name = "Total")]
    static extern ref int InheritedField(Derived? d);
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    static extern Record CreateRecord(string s);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern void Set(ref Record r, string s);
    [UnsafeAccessor(UnsafeAccessorKind.Field)]
    static extern ref string name(ref Record r);

    static int Main() {
        var b = Create("one");
        if (Label(b) != "one" || Read(b) != 3 || Read(new Derived()) != 5) return 1;
        Initialize(b, "two");
        if (Label(b) != "two" || Total(null) != 71) return 2;
        Total(null)++;
        if (Total(b) != 72) return 3;
        ref readonly string label = ref GetLabel(Create("alive"));
        GC.Collect();
        if (label != "alive") return 4;
        Record item = CreateRecord("first");
        if (item.Name != "first") return 5;
        Set(ref item, "second");
        if (name(ref item) != "second") return 6;
        name(ref item) = "last";
        if (item.Name != "last") return 7;
        try { InheritedField(null) = 1; return 8; }
        catch (MissingFieldException e) when (e.Message.Contains("Total")) {}
        try { Read(null!); return 9; }
        catch (NullReferenceException) {}
        return 0;
    }
}
"#, true);
}

#[test]
fn open_signature_overloads_and_constraint_implication() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

interface IView<T> {}
class Item : IView<Item> {}
class Tags<T> { public enum Tag : byte { Empty, Ready } }
class Store<T> {
    private static T last = default!;
    private static int count;
    private Tags<T>.Tag tag;
    private T value;
    static Store() { count = typeof(T) == typeof(int) ? 10 : 20; }
    private Store(T arg) { value = last = arg; }
    private int Pick(T arg) => 11;
    private int Pick(int arg) => 22;
    private static Type TypeOf<U>() => typeof(U);
    private T Read<U,V>(U sample) where U : V, IView<U> => value;
}
static class Access<T> {
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    public static extern Store<T> Create(T arg);
    [UnsafeAccessor(UnsafeAccessorKind.Field, Name = "value")]
    public static extern ref T Value(Store<T> s);
    [UnsafeAccessor(UnsafeAccessorKind.Field, Name = "tag")]
    public static extern ref Tags<T>.Tag Tag(Store<T> s);
    [UnsafeAccessor(UnsafeAccessorKind.StaticField, Name = "last")]
    public static extern ref T Last(Store<T>? s);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "Pick")]
    public static extern int Generic(Store<T> s, T arg);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "Pick")]
    public static extern int Concrete(Store<T> s, int arg);
    [UnsafeAccessor(UnsafeAccessorKind.StaticMethod)]
    public static extern Type TypeOf<U>(Store<T>? s);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    public static extern T Read<U,V>(Store<T> s, U sample) where U : V, IView<U>;
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "Read")]
    public static extern T Missing<U,V>(Store<T> s, U sample) where U : V;
}
class Program {
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "ToString")]
    static extern string Unknown<T>(T arg);
    [UnsafeAccessor(UnsafeAccessorKind.StaticField, Name = "count")]
    static extern ref int Count(Store<int>? marker);
    [UnsafeAccessor(UnsafeAccessorKind.StaticField, Name = "count")]
    static extern ref int Count(Store<string>? marker);
    static int Main() {
        // The target type is closed on the static marker. There are no
        // generic parameters on the declaring class or the accessors.
        if (Count((Store<int>?)null) != 10 || Count((Store<string>?)null) != 20) return 9;
        Count((Store<int>?)null) = 30;
        if (Count((Store<string>?)null) != 20) return 10;
        var a = Access<int>.Create(7);
        var b = Access<string>.Create("x");
        var c = Access<object>.Create(new Item());
        if (Access<int>.Generic(a, 1) != 11 || Access<int>.Concrete(a, 1) != 22) return 1;
        if (Access<int>.Last(null) != 7 || Access<string>.Last(null) != "x") return 2;
        if (!(Access<object>.Last(null) is Item)) return 3;
        Access<string>.Value(b) = "ok";
        if (Access<string>.Read<Item, object>(b, new Item()) != "ok") return 4;
        if (Access<object>.TypeOf<string>(null) != typeof(string)) return 5;
        if (Access<object>.TypeOf<Item>(null) != typeof(Item)) return 6;
        try { Access<string>.Missing<Item, object>(b, new Item()); return 7; }
        catch (InvalidProgramException) {}
        try { Unknown("text"); return 8; }
        catch (BadImageFormatException) {}
        Access<string>.Tag(b) = Tags<string>.Tag.Ready;
        if (Access<string>.Tag(b) != Tags<string>.Tag.Ready || Access<int>.Tag(a) != Tags<int>.Tag.Empty) return 11;
        return 0;
    }
}
"#, true);
}

#[test]
fn method_modifiers_function_pointers_and_delegate_targets() {
    check(r#"
using System;
using System.Reflection;
using System.Runtime.CompilerServices;

interface IValue {
    static virtual int Read() => 41;
}
class First : IValue {}
class Second : IValue {
    public static int Read() => 42;
}
unsafe class Methods {
    private int F(delegate* unmanaged[Stdcall, MemberFunction]<void> f) => 1;
    private int F(delegate* unmanaged[Cdecl, MemberFunction]<void> f) => 2;
    private int G(delegate* unmanaged[Cdecl]<void> f) => 3;
    private int Property { get; init; }
}
unsafe class Program {
    delegate int Reader();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    static extern Reader Create(object? o, nint address);
    static delegate*<int> Resolve<T>() where T : IValue => &T.Read;
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern int F(Methods o, delegate* unmanaged[Cdecl, MemberFunction]<void> f);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "F")]
    static extern int Ambiguous(Methods o, delegate* unmanaged[Cdecl, SuppressGCTransition]<void> f);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern int G(Methods o, delegate* unmanaged[Stdcall]<void> f);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "G")]
    static extern int Managed(Methods o, delegate*<void> f);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern void set_Property(Methods o, int value);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern int get_Property(Methods o);
    static int Main() {
        var o = new Methods();
        set_Property(o, 9);
        if (get_Property(o) != 9 || F(o, null) != 2 || G(o, null) != 3) return 1;
        try { Ambiguous(o, null); return 2; }
        catch (AmbiguousMatchException) {}
        try { Managed(o, null); return 3; }
        catch (MissingMethodException e) when (e.Message.Contains("G")) {}
        if (Create(null, (nint)Resolve<First>())() != 41) return 4;
        if (Create(null, (nint)Resolve<Second>())() != 42) return 5;
        return 0;
    }
}
"#, true);
}

#[test]
fn inaccessible_types_cast_and_copy_back_only_after_a_normal_return() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

unsafe class Program {
    class Item {}
    class Other {}
    class Hidden {
        private Item item;
        private Hidden(Item arg) { item = arg; }
        private Item Read() => item;
        private void Update(Item next, in Item before, ref Item existing, out Item old) {
            old = existing;
            existing = next;
            GC.Collect();
            if (item != before) throw new Exception();
        }
        private void Fail(ref Item arg) { arg = new Item(); throw new InvalidOperationException(); }
        private bool Matrix(Item[][,] items) => items.Length == 0;
        private bool Pointer(Item* p) => p == null;
        private static int Number() => 23;
    }

    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Program+Hidden, app, Version=1.0, Culture=neutral, PublicKeyToken=null")]
    static extern object Create([UnsafeAccessorType("Program+Item")] object value);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    [return: UnsafeAccessorType("Program+Item")]
    static extern object Read([UnsafeAccessorType("Program+Hidden")] object o);
    [UnsafeAccessor(UnsafeAccessorKind.StaticMethod)]
    static extern int Number([UnsafeAccessorType("Program+Hidden")] object? ignored);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern void Update([UnsafeAccessorType("Program+Hidden")] object o,
        [UnsafeAccessorType("Program+Item")] object next,
        [UnsafeAccessorType("Program+Item&")] in object before,
        [UnsafeAccessorType("Program+Item&")] ref object existing,
        [UnsafeAccessorType("Program+Item&")] out object old);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern void Fail([UnsafeAccessorType("Program+Hidden")] object o,
        [UnsafeAccessorType("Program+Item&")] ref object value);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern bool Matrix([UnsafeAccessorType("Program+Hidden")] object o,
        [UnsafeAccessorType("Program+Item[,][]")] object values);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    static extern bool Pointer([UnsafeAccessorType("Program+Hidden")] object o,
        [UnsafeAccessorType("Program+Item*")] void* p);
    [UnsafeAccessor(UnsafeAccessorKind.Field, Name = "item")]
    [return: UnsafeAccessorType("Program+Item&")]
    static extern ref object InvalidField([UnsafeAccessorType("Program+Hidden")] object o);
    static int Main() {
        object item = new Item(), next = new Item(), existing = item;
        object o = Create(item);
        if (Read(o) != item || Number(new Other()) != 23) return 1;
        Update(o, next, in item, ref existing, out object old);
        if (existing != next || old != item) return 2;
        try { Fail(o, ref existing); return 3; }
        catch (InvalidOperationException) {}
        if (existing != next) return 4;
        try { Create(new Other()); return 5; }
        catch (InvalidCastException) {}
        try { Read(new Other()); return 6; }
        catch (InvalidCastException) {}
        object wrong = new Other();
        try { Fail(o, ref wrong); return 7; }
        catch (InvalidCastException) {}
        try { object invalid = InvalidField(o); return 8; }
        catch (NotSupportedException) {}
        if (!Matrix(o, new Item[0][,]) || !Pointer(o, null)) return 9;
        return 0;
    }
}
"#, true);
}

#[test]
fn translated_generic_signatures_preserve_class_and_method_variables() {
    check(r#"
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;

class Hidden<T> {
    private Hidden() {}
    private List<T> Values() => new List<T>();
    private List<U> Values<U>() => new List<U>();
    private Type Map<W>(Dictionary<int, W> map, List<List<T[,][]>> arrays) => typeof(W);
}
class Access<T> {
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!0]], app")]
    public static extern object New();
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    [return: UnsafeAccessorType("System.Collections.Generic.List`1[[!0]]")]
    public static extern object Values([UnsafeAccessorType("Hidden`1[[!0]]")] object obj);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    [return: UnsafeAccessorType("System.Collections.Generic.List`1[[!!0]]")]
    public static extern object Values<U>([UnsafeAccessorType("Hidden`1[[!0]]")] object obj);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    public static extern Type Map<W>([UnsafeAccessorType("Hidden`1[[!0]]")] object obj,
        [UnsafeAccessorType("System.Collections.Generic.Dictionary`2[[System.Int32],[!!0]]")] object? map,
        [UnsafeAccessorType("System.Collections.Generic.List`1[[System.Collections.Generic.List`1[[!0[][,]]]]]")] object? arrays);
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!+0]]")]
    public static extern object BadIndex();
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "Values")]
    [return: UnsafeAccessorType("System.Collections.Generic.List`1[[System.Int32]]")]
    public static extern object WrongSignature([UnsafeAccessorType("Hidden`1[[!0]]")] object obj);
}
class Program {
    static int Main() {
        object o = Access<int>.New();
        if (o is not Hidden<int> || Access<int>.Values(o) is not List<int>) return 1;
        if (Access<int>.Values<string>(o) is not List<string>) return 2;
        if (Access<int>.Map<string>(o, null, null) != typeof(string)) return 3;
        try { Access<int>.BadIndex(); return 4; }
        catch (TypeLoadException) {}
        try { Access<int>.WrongSignature(o); return 5; }
        catch (MissingMethodException) {}
        return 0;
    }
}
"#, true);
}

#[test]
fn nested_opaque_arguments_bind_array_shapes_and_generic_constraints() {
    check(r#"
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;

class Token { public Token() {} }
class Hidden<T> {
    private List<T[,,]> Three(List<T[,,]> values) => values;
    private int Count(T[][,] input) => input.Length;
    private Z Create<Z>() where Z : class, new() => new Z();
    private object Select<W>(List<T> a, List<W> b) where W : T => b;
}
class Access<T> {
    const string Owner = "Hidden`1[ [!0] ], app";
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    [return: UnsafeAccessorType("System.Collections.Generic.List`1[[!0[,,]]]")]
    public static extern object Three([UnsafeAccessorType(Owner)] object receiver,
        [UnsafeAccessorType("System.Collections.Generic.List`1[ [!0[ , , ] ] ]")] object values);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    public static extern int Count([UnsafeAccessorType(Owner)] object receiver,
        [UnsafeAccessorType("!0[ , ] [ ]")] object input);
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    [return: UnsafeAccessorType("!!0")]
    public static extern object Create<Z>([UnsafeAccessorType(Owner)] object receiver) where Z : class, new();
    [UnsafeAccessor(UnsafeAccessorKind.Method)]
    public static extern object Select<W>([UnsafeAccessorType(Owner)] object receiver,
        [UnsafeAccessorType("System.Collections.Generic.List`1[[!0]]")] object a,
        [UnsafeAccessorType("System.Collections.Generic.List`1[[!!0]]")] object b) where W : T;
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "Select")]
    public static extern object Unconstrained<W>([UnsafeAccessorType(Owner)] object receiver,
        [UnsafeAccessorType("System.Collections.Generic.List`1[[!0]]")] object a,
        [UnsafeAccessorType("System.Collections.Generic.List`1[[!!0]]")] object b);
}
class Program {
    static int Main() {
        var receiver = new Hidden<int>();
        var arrays = new List<int[,,]>();
        if (!ReferenceEquals(Access<int>.Three(receiver, arrays), arrays)) return 1;
        if (Access<int>.Count(receiver, new int[3][,]) != 3) return 2;
        if (Access<int>.Create<Token>(receiver) is not Token) return 3;
        var a = new List<int>();
        var b = new List<int>();
        if (!ReferenceEquals(Access<int>.Select<int>(receiver, a, b), b)) return 4;
        try { Access<int>.Unconstrained<string>(receiver, a, new List<string>()); return 5; }
        catch (InvalidProgramException) {}
        return 0;
    }
}
"#, true);
}

#[test]
fn invalid_opaque_type_names_report_resolution_and_construction_errors_on_entry() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

class Hidden<T> {}
class Access<T> {
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!0 ]]")]
    public static extern object TrailingSpace();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!1]]")]
    public static extern object OutOfRange();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!!0]]")]
    public static extern object WrongScope();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!0]")]
    public static extern object BadSyntax();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!0],[!0]]")]
    public static extern object WrongArity();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("System.Object[[!0]]")]
    public static extern object NotGeneric();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("System.Int32")]
    public static extern object ValueType();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!0]],   ")]
    public static extern object EmptyQualification();
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    [return: UnsafeAccessorType("Hidden`1[[!0]]")]
    public static extern object Valid();
}
class Program {
    static int Main() {
        try { Access<int>.TrailingSpace(); return 1; }
        catch (TypeLoadException) {}
        try { Access<int>.OutOfRange(); return 2; }
        catch (TypeLoadException) {}
        try { Access<int>.WrongScope(); return 3; }
        catch (TypeLoadException) {}
        try { Access<int>.BadSyntax(); return 4; }
        catch (ArgumentException) {}
        try { Access<int>.WrongArity(); return 5; }
        catch (ArgumentException) {}
        try { Access<int>.NotGeneric(); return 6; }
        catch (InvalidOperationException) {}
        try { Access<int>.ValueType(); return 7; }
        catch (NotSupportedException) {}
        try { Access<int>.EmptyQualification(); return 8; }
        catch (ArgumentException) {}
        return Access<int>.Valid() is Hidden<int> ? 0 : 9;
    }
}
"#, true);
}

#[test]
fn malformed_declarations_fail_on_entry_and_can_be_caught() {
    check(r#"
using System;
using System.Runtime.CompilerServices;

struct Counter { public int value; }
unsafe class Program {
    [UnsafeAccessor(UnsafeAccessorKind.Field, Name = "value")]
    static extern int Copy(ref Counter c);
    [UnsafeAccessor(UnsafeAccessorKind.Field, Name = "value")]
    static extern ref int Unrooted(Counter c);
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "ToString")]
    extern string Instance(object o);
    [UnsafeAccessor(UnsafeAccessorKind.Constructor, Name = ".ctor")]
    static extern Program Named();
    [UnsafeAccessor((UnsafeAccessorKind)99)]
    static extern void Unknown(Program p);
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    static extern void NoType();
    [UnsafeAccessor(UnsafeAccessorKind.Method, Name = "ToString")]
    static extern string Pointer(int* p);
    [UnsafeAccessor(UnsafeAccessorKind.StaticMethod, Name = "Target")]
    static extern long WrongReturn(Program p);
    [UnsafeAccessor(UnsafeAccessorKind.StaticMethod, Name = "Target")]
    static extern int Valid(Program p);
    // Must not prevent constructing Program or invoking other accessors.
    [UnsafeAccessor(UnsafeAccessorKind.Field)]
    static extern void NeverUsed();

    static int Target() => 17;
    static int Main() {
        var p = new Program();
        if (Valid(p) != 17) return 1;
        var c = new Counter { value = 2 };
        try { Copy(ref c); return 2; }
        catch (BadImageFormatException e) when (e.HResult == unchecked((int)0x8007000b)) {}
        try { Unrooted(c) = 4; return 3; }
        catch (BadImageFormatException) {}
        try { p.Instance(p); return 4; }
        catch (BadImageFormatException) {}
        try { Named(); return 5; }
        catch (BadImageFormatException) {}
        try { Unknown(p); return 6; }
        catch (BadImageFormatException) {}
        try { NoType(); return 7; }
        catch (BadImageFormatException) {}
        try { Pointer(null); return 8; }
        catch (BadImageFormatException) {}
        try { WrongReturn(p); return 9; }
        catch (MissingMethodException) {}
        return c.value == 2 ? 0 : 10;
    }
}
"#, true);
}

#[test]
fn a_local_attribute_with_the_same_full_name_cannot_enable_access() {
    // This is a Lumen binding invariant. The runtime can synthesize
    // accessor bodies only for attributes bound to its own CoreLib.
    check(r#"
using System;
using System.Runtime.CompilerServices;
namespace System.Runtime.CompilerServices {
    [AttributeUsage(AttributeTargets.Method)]
    sealed class UnsafeAccessorAttribute : Attribute {
        public UnsafeAccessorAttribute(UnsafeAccessorKind kind) {}
    }
}
class Hidden {
    private Hidden() {}
}
class Program {
    [UnsafeAccessor(UnsafeAccessorKind.Constructor)]
    static extern Hidden Create();
    static int Main() {
        try { Create(); return 1; }
        catch (InvalidProgramException) { return 0; }
    }
}
"#, false);
}
