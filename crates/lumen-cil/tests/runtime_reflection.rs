//! Reflection crosses the managed calling convention in both directions.
//! Keep the same expectations in the interpreter and both JIT modes.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn run(src: &str, expected: &str) {
    let Some(dll) = dotnet::build("cil-runtime-reflection", src) else { return };
    check(&dll, expected);
}

fn check(dll: &std::path::Path, expected: &str) {
    for &mode in dotnet::MODES {
        let result = dotnet::run(dll, Some(mode), Duration::from_secs(30));
        assert_eq!(result.code, 0, "{mode}: {}\n{}", result.stdout, result.stderr);
        assert_eq!(result.stdout.trim(), expected, "{mode}: {}", result.stderr);
    }
}

#[test]
fn reflection_round_trips_typed_pointers_and_wraps_throwing_methods() {
    run(r#"
using System;
using System.Reflection;
unsafe class Program {
    static int* location;
    public static int* Echo(int* p) { GC.Collect(); return p; }
    public static void* AsVoid(void* p) => p;
    public static ref int* Address() => ref location;
    public static int* Fail() => throw new InvalidOperationException();
    static int Main() {
        var type = typeof(Program);
        var echo = type.GetMethod("Echo");
        int n = 57;
        var boxed = Pointer.Box(&n, typeof(int*));
        var returned = echo.Invoke(null, new object[] { boxed });
        if (!(returned is Pointer) || *(int*)Pointer.Unbox(returned) != 57) return 1;
        if (Pointer.Unbox(echo.Invoke(null, new object[] { (IntPtr)(&n) })) != &n) return 2;
        if (Pointer.Unbox(echo.Invoke(null, new object[] { null })) != null) return 3;
        if (Pointer.Unbox(type.GetMethod("AsVoid").Invoke(null, new object[] { returned })) != &n) return 4;
        location = &n;
        if (Pointer.Unbox(type.GetMethod("Address").Invoke(null, null)) != &n) return 5;
        location = null;
        try { echo.Invoke(null, new object[] { Pointer.Box(&n, typeof(short*)) }); return 6; }
        catch (ArgumentException) {}
        try { type.GetMethod("Fail").Invoke(null, null); return 7; }
        catch (TargetInvocationException e) when (e.InnerException is InvalidOperationException) {}
        return 0;
    }
}
"#, "");
}

#[test]
fn reflection_pointer_slots_and_scalar_widening_match_the_default_binder() {
    reference(r#"
using System;
using System.Reflection;
unsafe class Program {
    static int calls;
    public static void Change(ref int* p) { calls++; p = null; }
    public static int AcceptChar(char c) => c;
    public static int AcceptUshort(ushort n) => n;
    public static int AcceptShort(short n) => n;
    static int Main() {
        var type = typeof(Program);
        int n = 41;
        var change = type.GetMethod(nameof(Change))!;
        var slot = Pointer.Box(&n, typeof(int*));
        object?[] args = { slot };
        try { change.Invoke(null, args); return 1; }
        catch (ArgumentException) {}
        if (!ReferenceEquals(slot, args[0])) return 2;
        args[0] = (IntPtr)(&n);
        try { change.Invoke(null, args); return 3; }
        catch (ArgumentException) {}
        args[0] = null;
        try { change.Invoke(null, args); return 4; }
        catch (NullReferenceException) {}
        if (calls != 0 || n != 41) return 5;
        args[0] = (ushort)0xff11;
        if ((int)type.GetMethod(nameof(AcceptChar))!.Invoke(null, args)! != 0xff11) return 6;
        if (args[0] is not ushort) return 7;
        args[0] = (char)0xf511;
        if ((int)type.GetMethod(nameof(AcceptUshort))!.Invoke(null, args)! != 0xf511) return 8;
        try { type.GetMethod(nameof(AcceptShort))!.Invoke(null, args); return 9; }
        catch (ArgumentException) {}
        return 0;
    }
}
"#);
}

fn reference(source: &str) {
    let Some(dll) = dotnet::build("cil-runtime-reflection", source) else { return };
    dotnet::assert_reference(&dll);
    check(&dll, "");
}

#[test]
fn function_pointer_types_retain_signature_identity_and_visibility() {
    reference(r#"
using System;
using System.Collections.Generic;
unsafe class Program {
    private struct Hidden {}
    public static delegate*<T[], T> Select<T>() => null;

    static int Main() {
        Type managed = typeof(delegate*<int, ref long, int>);
        Type native = typeof(delegate* unmanaged[Cdecl]<int, ref long, int>);
        Type std = typeof(delegate* unmanaged[Stdcall]<int, ref long, int>);
        if (native != std || native == managed || managed == typeof(IntPtr)) return 1;
        if (!managed.IsFunctionPointer || managed.IsUnmanagedFunctionPointer || !native.IsUnmanagedFunctionPointer) return 2;
        if (!managed.IsClass || managed.IsPointer || managed.HasElementType || managed.IsTypeDefinition || managed.IsValueType) return 3;
        if (managed.GetElementType() != null || managed.BaseType != null || managed.Name != "" || managed.Namespace != null) return 4;
        if (managed.FullName != null || managed.AssemblyQualifiedName != null || managed.Assembly == null || managed.Module == null) return 5;
        if (managed.ToString() != "System.Int32(System.Int32, System.Int64&)" || native.GetFunctionPointerCallingConventions().Length != 0) return 6;
        Type[] parameters = managed.GetFunctionPointerParameterTypes();
        if (parameters.Length != 2 || parameters[0] != typeof(int) || parameters[1] != typeof(long).MakeByRefType()) return 7;
        if (typeof(int).MakeFunctionPointerType(parameters) != managed || typeof(int).MakeFunctionPointerType(parameters, true) != native) return 8;
        parameters[0] = typeof(bool);
        if (managed.GetFunctionPointerParameterTypes()[0] != typeof(int) || native.GetFunctionPointerReturnType() != typeof(int)) return 9;
        if (typeof(void).MakeFunctionPointerType(null) != typeof(delegate*<void>)) return 10;
        if (typeof(delegate*<delegate*<int>>).ToString() != "System.Int32()()") return 11;
        if (!managed.IsVisible || typeof(delegate*<Hidden, void>).IsVisible || typeof(delegate*<Hidden>).IsVisible) return 12;
        if (typeof(List<Hidden>).IsVisible || !typeof(List<int[]>).IsVisible || typeof(Hidden[]).IsVisible) return 13;
        var method = typeof(Program).GetMethod(nameof(Select))!;
        var open = method.ReturnType;
        if (!open.IsFunctionPointer || !open.ContainsGenericParameters || open.GetFunctionPointerReturnType() != method.GetGenericArguments()[0]) return 14;
        Type closed = method.MakeGenericMethod(typeof(long)).ReturnType;
        if (closed != typeof(delegate*<long[], long>) || closed.ContainsGenericParameters) return 15;
        try { typeof(int).GetFunctionPointerReturnType(); return 16; } catch (InvalidOperationException) {}
        try { typeof(int).MakeFunctionPointerType(new[]{typeof(void)}); return 17; } catch (ArgumentException) {}
        try { typeof(int).MakeFunctionPointerType(new Type[] { null! }); return 18; } catch (ArgumentNullException) {}
        try { typeof(List<>).MakeGenericType(managed); return 19; } catch (ArgumentException) {}
        return 0;
    }
}
"#);
}

#[test]
fn enum_attribute_fields_and_properties_use_the_declared_width() {
    reference(r#"
using System;
public enum Small : byte { High = 251 }
public enum Large : long { High = 0x1234567887654321L }
public class BaseAttribute : Attribute { public Small Flag; }
public sealed class MeasureAttribute : BaseAttribute {
    public Large Length { get; set; }
    public string? Label;
    public int Position;
}
class Program {
    [Measure(Flag = Small.High, Length = Large.High, Label = "z", Position = 17)]
    public int X;
    static int Main() {
        var field = typeof(Program).GetField(nameof(X))!;
        var attrs = field.GetCustomAttributes(typeof(MeasureAttribute), false);
        if (attrs.Length != 1 || attrs[0] is not MeasureAttribute a) return 1;
        if (a.Flag != Small.High || a.Length != Large.High) return 2;
        if (a.Label != "z" || a.Position != 17) return 3;
        return 0;
    }
}
"#);
}

#[test]
fn function_pointer_field_method_and_array_storage_round_trip_as_words() {
    reference(r#"
using System;
namespace reflected { public struct Key {} public enum Code { Start } }
unsafe class Program {
    public delegate*<int,int> Callback;
    public delegate*<int,int> Hook => Callback;
    public string this[reflected.Key key] => "item";
    public static delegate*<int,int> Global;
    public static delegate*<int,int> First = &Add;
    [ThreadStatic] public static delegate*<int,int> Local;
    public Program() {}
    public Program(string text, ref int x) { x = text.Length; }
    public static int[] Mixed(ref int x, string[] names, IntPtr address, reflected.Code code, int* p) => new[] { x };
    public static delegate*<int,int> Echo(delegate*<int,int> callback) { GC.Collect(); return callback; }
    static int Add(int x) => x + 17;
    static int Main() {
        var obj = new Program();
        var field = typeof(Program).GetField(nameof(Callback))!;
        var global = typeof(Program).GetField(nameof(Global))!;
        var echo = typeof(Program).GetMethod(nameof(Echo))!;
        var signature = typeof(delegate*<int,int>);
        if (field.FieldType != signature || echo.ReturnType != signature || echo.GetParameters()[0].ParameterType != signature) return 1;
        if (field.GetValue(obj) is not IntPtr zero || zero != 0) return 2;
        delegate*<int,int> ptr = &Add;
        var pointer = (IntPtr)ptr;
        field.SetValue(obj, pointer);
        if (obj.Callback(3) != 20 || (IntPtr)field.GetValue(obj)! != pointer) return 3;
        var result = echo.Invoke(null, new object[] { pointer });
        if (result is not IntPtr word || word != pointer) return 4;
        global.SetValue(null, result);
        GC.Collect();
        if (Global(11) != 28 || (IntPtr)global.GetValue(null)! != pointer) return 5;
        var callbacks = new delegate*<int,int>[2];
        callbacks[1] = Global;
        if (callbacks[0] != null || callbacks[1](2) != 19 || callbacks.GetType().GetElementType() != signature) return 6;
        // The slow setter accepts null. After initialization the word
        // accessor needs a boxed IntPtr, even for a zero function pointer.
        try { global.SetValue(null, null); return 14; } catch (NullReferenceException) {}
        if (Global(1) != 18) return 15;
        global.SetValue(null, IntPtr.Zero);
        if (Global != null) return 7;
        var first = typeof(Program).GetField(nameof(First))!;
        if (First == null) return 16;
        first.SetValue(null, null);
        if (First != null) return 17;
        var local = typeof(Program).GetField(nameof(Local))!;
        local.SetValue(null, pointer);
        if (Local(10) != 27) return 18;
        local.SetValue(null, null);
        if (Local != null) return 19;
        try { field.SetValue(obj, 42); return 8; } catch (ArgumentException) {}
        if (field.ToString() != "System.Int32(System.Int32) Callback") return 9;
        if (echo.ToString() != "System.Int32(System.Int32) Echo(System.Int32(System.Int32))") return 10;
        if (typeof(Program).GetProperty(nameof(Hook))!.ToString() != "System.Int32(System.Int32) Hook") return 11;
        if (typeof(Program).GetProperty("Item")!.ToString() != "System.String Item [reflected.Key]") return 12;
        var constructor = typeof(Program).GetConstructor(new[] { typeof(string), typeof(int).MakeByRefType() });
        if (constructor!.ToString() != "Void .ctor(System.String, Int32 ByRef)") {
            Console.WriteLine(constructor.ToString()); return 13;
        }
        var mixed = typeof(Program).GetMethod(nameof(Mixed))!;
        if (mixed.ToString() != "Int32[] Mixed(Int32 ByRef, System.String[], IntPtr, reflected.Code, Int32*)") {
            Console.WriteLine(mixed.ToString()); return 20;
        }
        if (!typeof(IntPtr).IsPrimitive || typeof(reflected.Code).IsPrimitive) return 21;
        return 0;
    }
}
"#);
}

#[test]
fn custom_binder_converts_members_and_copies_arguments_back_only_on_success() {
    reference(r#"
using System;
using System.Globalization;
using System.Reflection;
class Adapter : Binder {
    public int Calls;
    public CultureInfo Culture = CultureInfo.InvariantCulture;
    public override object ChangeType(object value, Type type, CultureInfo? culture) {
        Calls++;
        if (type != typeof(int) || !ReferenceEquals(culture, Culture)) throw new InvalidOperationException();
        GC.Collect();
        if ((string)value == "bad") throw new FormatException();
        return 41;
    }
    public override FieldInfo BindToField(BindingFlags f, FieldInfo[] m, object v, CultureInfo? c) => throw new Exception();
    public override MethodBase BindToMethod(BindingFlags f, MethodBase[] m, ref object?[] a, ParameterModifier[]? p,
        CultureInfo? c, string[]? n, out object? state) => throw new Exception();
    public override void ReorderArgumentArray(ref object?[] a, object state) => throw new Exception();
    public override MethodBase? SelectMethod(BindingFlags f, MethodBase[] m, Type[] t, ParameterModifier[]? p) => throw new Exception();
    public override PropertyInfo? SelectProperty(BindingFlags f, PropertyInfo[] m, Type? t, Type[]? i,
        ParameterModifier[]? p) => throw new Exception();
}
class Target {
    public int Number;
    public Target(int n) => Number = n;
    public int Add(int n) => Number + n;
    public void Fail(int n) => throw new InvalidOperationException();
}
class Program {
    static int Main() {
        var b = new Adapter();
        var c = b.Culture;
        var t = typeof(Target);
        var ctor = t.GetConstructor(new Type[] { typeof(int) })!;
        object[] args = { "ok" };
        var h = (Target)ctor.Invoke(0, b, args, c);
        if (h.Number != 41 || b.Calls != 1 || (int)args[0] != 41) return 1;
        var f = t.GetField("Number")!;
        f.SetValue(h, (short)9, 0, b, c);
        if (h.Number != 9 || b.Calls != 1) return 2;
        try { f.SetValue(h, "ok", BindingFlags.ExactBinding, b, c); return 3; } catch (ArgumentException) {}
        if (h.Number != 9 || b.Calls != 1) return 4;
        f.SetValue(h, "ok", 0, b, c);
        if (h.Number != 41 || b.Calls != 2) return 5;
        args[0] = "ok";
        var m = t.GetMethod("Add")!;
        if ((int)m.Invoke(h, 0, b, args, c)! != 82 || b.Calls != 3 || (int)args[0] != 41) return 6;
        args[0] = "bad";
        try { m.Invoke(h, 0, b, args, c); return 7; } catch (FormatException) {}
        if ((string)args[0] != "bad" || b.Calls != 4) return 8;
        args[0] = "ok";
        try { t.GetMethod("Fail")!.Invoke(h, 0, b, args, c); return 9; }
        catch (TargetInvocationException e) { if (e.InnerException is not InvalidOperationException) return 10; }
        if ((string)args[0] != "ok" || b.Calls != 5) return 11;
        return 0;
    }
}
"#);
}

#[test]
fn reflected_static_writes_observe_reentrant_and_completed_initializers() {
    reference(r#"
using System;
using System.Reflection;
class Inside {
    static readonly string Value;
    public static readonly string Observed;
    public static FieldInfo Field => typeof(Inside).GetField(nameof(Value), BindingFlags.Static | BindingFlags.NonPublic)!;
    static Inside() {
        Value = "initial";
        var f = Field;
        f.SetValue(null, "during");
        int token = 7;
        if ((string)f.GetValueDirect(__makeref(token))! != "during") throw new Exception();
        f.SetValueDirect(__makeref(token), "final");
        Observed = Value;
    }
}
class Lazy<T> {
    public static readonly long Number;
    static Lazy() { Program.Runs++; Number = 42; }
}
class Broken {
    public static int Field;
    static Broken() { Program.Runs++; throw new InvalidOperationException(); }
}
class Program {
    public static int Runs;
    static int Main() {
        int token = 9;
        if (Inside.Observed != "final") return 1;
        try { Inside.Field.SetValue(null, "after"); return 2; } catch (FieldAccessException) {}
        try { Inside.Field.SetValueDirect(__makeref(token), "after"); return 3; } catch (FieldAccessException) {}
        if ((string)Inside.Field.GetValue(null)! != "final") return 4;
        var a = typeof(Lazy<long>).GetField("Number")!;
        var b = typeof(Lazy<int>).GetField("Number")!;
        if (Runs != 0) return 5;
        try { a.SetValue(null, 99L); return 6; } catch (FieldAccessException) {}
        if (Runs != 1 || (long)a.GetValue(null)! != 42) return 7;
        try { b.SetValueDirect(__makeref(token), 99L); return 8; } catch (FieldAccessException) {}
        if (Runs != 2 || (long)b.GetValue(null)! != 42) return 9;
        var f = typeof(Broken).GetField("Field")!;
        for (int i = 0; i < 2; i++) {
            try {
                if (i == 0) f.GetValue(null);
                else f.SetValue(null, 5);
                return 10;
            } catch (TargetInvocationException e) {
                if (e.InnerException is not TypeInitializationException init ||
                    init.InnerException is not InvalidOperationException) return 12;
            }
        }
        if (Runs != 3 || token != 9) return 11;
        return 0;
    }
}
"#);
}

#[test]
fn reflected_fields_keep_boxed_copies_and_managed_borrows_distinct() {
    reference(r#"
using System;
using System.Reflection;
struct Position { public string Label; public long X; }
class Holder<T> {
    public T Data;
    public static T Current;
    public int? Optional;
}
class Derived : Holder<Position> {}
unsafe class Program {
    public int* Address;
    static int Main() {
        var p = new Position { X = 5, Label = "old" };
        var x = typeof(Position).GetField(nameof(Position.X))!;
        object saved = p;
        x.SetValue(saved, (short)7);
        if (p.X != 5 || ((Position)saved).X != 7) return 1;
        x.SetValueDirect(__makeref(p), 13L);
        if (p.X != 13 || (long)x.GetValueDirect(__makeref(p))! != 13) return 2;
        try { x.SetValueDirect(__makeref(p), null!); return 3; } catch (ArgumentNullException) {}
        try { x.GetValueDirect(__makeref(saved)); } catch (Exception) { return 4; }
        try { x.SetValue(saved, "bad"); return 5; } catch (ArgumentException) {}
        try { x.GetValue(null); return 6; } catch (TargetException) {}
        try { x.GetValue(new object()); return 7; } catch (ArgumentException) {}
        var h = new Derived();
        var data = typeof(Holder<Position>).GetField("Data")!;
        data.SetValueDirect(__makeref(h), p);
        if (h.Data.X != 13 || (long)x.GetValue(saved)! != 7) return 8;
        var copy = data.GetValue(h)!;
        x.SetValue(copy, 19L);
        if (h.Data.X != 13 || ((Position)copy).X != 19) return 9;
        var current = typeof(Holder<Position>).GetField("Current")!;
        ref Position alias = ref Holder<Position>.Current;
        current.SetValue(null, new Position { X = 31, Label = new string('k', 9) });
        GC.Collect();
        if (alias.X != 31 || alias.Label.Length != 9) return 10;
        alias.X = 39;
        if (((Position)current.GetValue(null)!).X != 39) return 11;
        current.SetValue(null, null);
        if (alias.X != 0 || alias.Label != null) return 12;
        var optional = typeof(Holder<Position>).GetField("Optional")!;
        optional.SetValue(h, 6);
        if (h.Optional != 6 || (int)optional.GetValue(h)! != 6) return 13;
        optional.SetValue(h, null);
        if (h.Optional.HasValue || optional.GetValue(h) != null) return 14;
        int n = 67;
        var box = new Program();
        var ptr = typeof(Program).GetField("Address")!;
        ptr.SetValue(box, Pointer.Box(&n, typeof(int*)));
        if (box.Address != &n || Pointer.Unbox(ptr.GetValue(box)!) != &n) return 15;
        return 0;
    }
}
"#);
}

#[test]
fn reflected_literals_preserve_enum_type_and_utf16_metadata() {
    reference(r#"
using System;
using System.Reflection;
enum Flag : short { First = -17 }
class Values {
    public const float Single = 1.75f;
    public const double Double = -9.25;
    public const string Text = "a\0\ud801";
    public const string Empty = null;
    public static int Field;
    static Values() { Program.Started = true; }
}
class Program {
    public static bool Started;
    static int Main() {
        var f = typeof(Flag).GetField("First")!;
        if (f.GetValue(null) is not Flag || (Flag)f.GetValue(null)! != Flag.First) return 1;
        if (f.GetRawConstantValue() is not short || (short)f.GetRawConstantValue()! != -17) return 2;
        try { f.SetValue(null, Flag.First); return 3; } catch (FieldAccessException) {}
        var t = typeof(Values);
        if ((float)t.GetField("Single")!.GetRawConstantValue()! != 1.75f) return 4;
        if ((double)t.GetField("Double")!.GetValue(null)! != -9.25) return 5;
        var s = (string)t.GetField("Text")!.GetValue(null)!;
        if (s.Length != 3 || s[1] != 0 || s[2] != 0xd801) return 6;
        if (t.GetField("Empty")!.GetRawConstantValue() != null) return 7;
        try { t.GetField("Field")!.GetRawConstantValue(); return 8; } catch (InvalidOperationException) {}
        return Started ? 9 : 0;
    }
}
"#);
}

#[test]
fn delegate_binding_preserves_open_receivers_and_closed_argument_lists() {
    run(r#"
using System;
class Body {
    public virtual int Score(int x) => x + 1;
    public static int Count(string s, int x) => (s?.Length ?? 10) + x;
}
class Actor : Body {
    public override int Score(int x) => x * 2;
}
class Program {
    static int Main() {
        var m = typeof(Body).GetMethod("Score");
        var open = (Func<Body,int,int>) Delegate.CreateDelegate(typeof(Func<Body,int,int>), null, m);
        if (open.Target != null || open(new Body(), 7) != 8 || open(new Actor(), 7) != 14) return 1;
        if ((int)open.DynamicInvoke(new Actor(), 4) != 8) return 2;
        var closed = (Func<int,int>) m.CreateDelegate(typeof(Func<int,int>), new Actor());
        if (closed(8) != 16 || (int)closed.DynamicInvoke(9) != 18) return 3;
        var f = typeof(Body).GetMethod("Count");
        var partial = (Func<int,int>) Delegate.CreateDelegate(typeof(Func<int,int>), "abc", f);
        if (partial(4) != 7 || (int)partial.DynamicInvoke(2) != 5) return 4;
        var empty = (Func<int,int>) Delegate.CreateDelegate(typeof(Func<int,int>), null, f);
        if (empty(3) != 13) return 5;
        if (Delegate.CreateDelegate(typeof(Func<string,int>), m, false) != null) return 6;
        return 0;
    }
}
"#, "");
}

#[test]
fn assembly_and_module_identity_follow_managed_callers() {
    run(r#"
using System;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.Loader;

public sealed class Program
{
    public sealed class Exported { }
    private sealed class Hidden { }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static Assembly Caller() => Assembly.GetCallingAssembly();

    static int Main()
    {
        Assembly a = Assembly.GetExecutingAssembly();
        if (a != typeof(Program).Assembly || a != typeof(Program[]).Assembly ||
            a != Assembly.GetEntryAssembly() || a != Caller() || a == typeof(object).Assembly) return 1;
        if (a.GetName().Name != "app" || a.GetName().FullName != a.FullName ||
            a.EntryPoint?.DeclaringType != typeof(Program) || a.EntryPoint.Name != "Main") return 2;
        Module m = a.ManifestModule;
        if (m != typeof(Exported).Module || m != a.EntryPoint.Module || m.Assembly != a ||
            m != a.GetModule(m.ScopeName) || m == typeof(object).Module) return 3;
        if (a.GetType(typeof(Hidden).FullName!) != typeof(Hidden) ||
            a.GetType("program+exported", true, true) != typeof(Exported) ||
            a.GetType("System.String") != null || Type.GetType("Unknown.Namespace.Missing") != null) return 4;
        if (Type.GetType(typeof(Exported).AssemblyQualifiedName!) != typeof(Exported)) return 5;
        bool seen = false;
        foreach (Type t in a.GetTypes()) if (t == typeof(Hidden)) seen = true;
        if (!seen) return 6;
        seen = false;
        foreach (Type t in a.GetExportedTypes())
        {
            if (t == typeof(Hidden)) return 7;
            if (t == typeof(Exported)) seen = true;
        }
        if (!seen) return 8;
        var alc = AssemblyLoadContext.GetLoadContext(a);
        if (alc == null || alc != AssemblyLoadContext.Default || alc.IsCollectible ||
            alc != AssemblyLoadContext.GetLoadContext(typeof(object).Assembly)) return 9;
        alc.Unloading += context => Console.WriteLine(context == AssemblyLoadContext.Default ? "exit" : "wrong");
        Console.WriteLine("ready");
        return 0;
    }
}
"#, "ready\nexit");
}

#[test]
fn private_load_context_isolates_types_and_statics_and_raises_unloading_once() {
    run(r#"
using System;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.Loader;

public interface IDelta { int Amount(); }
public class Delta : IDelta { public int Amount() => 5; }
public class Program
{
    static int total;
    static int unloaded;
    public static int Add(IDelta delta) => total += delta.Amount();

    [MethodImpl(MethodImplOptions.NoInlining)]
    static WeakReference UnloadEmpty()
    {
        var empty = new AssemblyLoadContext("empty", isCollectible: true);
        var weak = new WeakReference(empty);
        empty.Unload();
        return weak;
    }

    static int Main()
    {
        var caller = Assembly.GetExecutingAssembly();
        var context = new AssemblyLoadContext("scene", isCollectible: true);
        context.Unloading += c => { if (c == context) unloaded++; };
        var copy = context.LoadFromAssemblyPath(caller.Location);
        if (copy == caller || !copy.IsCollectible || AssemblyLoadContext.GetLoadContext(copy) != context) return 1;
        if (context.LoadFromAssemblyPath(caller.Location) != copy || context.LoadFromAssemblyName(caller.GetName()) != copy) return 2;
        var program = copy.GetType(typeof(Program).FullName!)!;
        var delta = copy.GetType(typeof(Delta).FullName!)!;
        if (program == typeof(Program) || !program.IsCollectible || delta == typeof(Delta)) return 3;
        var add = program.GetMethod("Add")!;
        if (!add.IsCollectible || add.Module != copy.ManifestModule) return 9;
        var args = new object[] { Activator.CreateInstance(delta)! };
        if ((int)add.Invoke(null, args)! != 5 || (int)add.Invoke(null, args)! != 10 || total != 0) return 4;
        try { add.Invoke(null, new object[] { new Delta() }); return 5; }
        catch (ArgumentException) { }
        context.Unload();
        context.Unload();
        if (unloaded != 1 || AssemblyLoadContext.GetLoadContext(copy) != context) return 6;
        try { context.LoadFromAssemblyPath(caller.Location); return 7; }
        catch (InvalidOperationException) { }
        var weak = UnloadEmpty();
        GC.Collect();
        GC.WaitForPendingFinalizers();
        GC.Collect();
        if (weak.IsAlive) return 8;
        return 0;
    }
}
"#, "");
}

#[test]
fn reflected_array_descriptors_respect_rank_and_lower_bounds() {
    run(r#"
using System;
class Program
{
    static int Main()
    {
        var vector = typeof(int).MakeArrayType();
        var rankOne = typeof(int).MakeArrayType(1);
        if (vector != typeof(int[]) || vector == rankOne || rankOne.GetArrayRank() != 1) return 1;
        var a = Array.CreateInstanceFromArrayType(rankOne, new int[] { 4 }, new int[] { -3 });
        if (a.GetType() != rankOne || a.GetLowerBound(0) != -3 || a.GetUpperBound(0) != 0) return 2;
        if (Array.CreateInstance(typeof(int), new int[] { 4 }, new int[] { 0 }).GetType() != vector) return 3;
        try { Array.CreateInstanceFromArrayType(vector, new int[] { 2 }, new int[] { 1 }); return 4; }
        catch (ArgumentException) { }
        try { Array.CreateInstanceFromArrayType(typeof(int[,]), new int[] { 3 }); return 5; }
        catch (ArgumentException) { }
        return 0;
    }
}
"#, "");
}

#[test]
fn class_initializers_and_activation_preserve_their_different_contracts() {
    run(r#"
using System;
using System.Reflection;
using System.Runtime.CompilerServices;

class Program
{
    static int started, failed;

    class Once
    {
        static Once() {
            started++;
            RuntimeHelpers.RunClassConstructor(typeof(Once).TypeHandle);
        }
    }

    class Broken
    {
        static Broken() { failed++; throw new InvalidOperationException(); }
    }

    class Hidden
    {
        public int Value;
        private Hidden() { Value = 9; }
        public Hidden(long x) { Value = (int)x; }
    }

    class Throws { public Throws() { throw new ArgumentException(); } }
    struct Plain { public int Value; }
    struct Point
    {
        public int Value;
        public string Name;
        public Point() { Value = 42; Name = "initialized"; }
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static T Create<T>() => Activator.CreateInstance<T>();

    static int Main()
    {
        RuntimeHelpers.RunClassConstructor(typeof(Once).TypeHandle);
        RuntimeHelpers.RunClassConstructor(typeof(Once).TypeHandle);
        if (started != 1) return 1;
        for (int i = 0; i < 2; i++)
        {
            try { RuntimeHelpers.RunClassConstructor(typeof(Broken).TypeHandle); return 2; }
            catch (TypeInitializationException) { }
        }
        if (failed != 1) return 3;
        var p = Create<Point>();
        if (p.Value != 42 || p.Name != "initialized" || Create<Plain>().Value != 0) return 4;
        if (Create<int?>().HasValue || Activator.CreateInstance(typeof(int?)) != null) return 5;
        try { Activator.CreateInstance(typeof(Hidden)); return 6; }
        catch (MissingMethodException) { }
        if (((Hidden)Activator.CreateInstance(typeof(Hidden), true)!).Value != 9) return 7;
        if (((Hidden)RuntimeHelpers.GetUninitializedObject(typeof(Hidden))).Value != 0) return 8;
        if (((Hidden)Activator.CreateInstance(typeof(Hidden), new object[] { 17 })!).Value != 17) return 9;
        try { Create<Throws>(); return 10; }
        catch (TargetInvocationException e) { if (e.InnerException is not ArgumentException) return 11; }
        var cctor = typeof(Once).TypeInitializer!;
        if (cctor.Name != ".cctor" || cctor.DeclaringType != typeof(Once)) return 12;
        cctor.Invoke(null, BindingFlags.Default, null, null, null);
        return started == 1 ? 0 : 13;
    }
}
"#, "");
}

#[test]
fn closed_type_initializers_keep_partial_values_and_failures_across_collection() {
    run(r#"
using System;
using System.Runtime.CompilerServices;

class Program {
    static int starts;
    class Slot<T> {
        public static int Value;
        static Slot() {
            Value = ++starts;
            RuntimeHelpers.RunClassConstructor(typeof(Slot<T>).TypeHandle);
            GC.Collect();
            if (typeof(T) == typeof(string))
                throw new InvalidOperationException("closed failure");
            Value += 40;
        }
    }

    static int Main() {
        if (Slot<int>.Value != 41) return 1;
        for (int i = 0; i < 2; i++) {
            try {
                RuntimeHelpers.RunClassConstructor(typeof(Slot<string>).TypeHandle);
                return 2;
            } catch (TypeInitializationException e) {
                if (e.InnerException is not InvalidOperationException inner
                    || inner.Message != "closed failure") return 3;
            }
            GC.Collect();
        }
        if (Slot<object>.Value != 43 || Slot<int>.Value != 41) return 4;
        return starts == 3 ? 0 : 5;
    }
}
"#, "");
}

#[test]
fn reflection_preserves_open_parameters_and_invokes_closed_instantiations() {
    run(r#"
using System;
using System.Reflection;

class Box<T> where T : class
{
    public static U Echo<U>(T _, U value) where U : struct => value;
    public static T Identity(T value) => value;
    public static T[] IdentityArray(T[] values) => values;
    public static T[,] IdentityMatrix(T[,] values) => values;
}

class Program
{
    static int Main()
    {
        var open = typeof(Box<>);
        var t = open.GetGenericArguments()[0];
        if (open.GenericTypeArguments.Length != 0 || !t.IsGenericTypeParameter || t.Name != "T" ||
            t.GenericParameterPosition != 0 || t.DeclaringType != open || t.FullName != null ||
            t.Assembly != open.Assembly || t != open.GetGenericArguments()[0]) return 1;
        if ((t.GenericParameterAttributes & GenericParameterAttributes.ReferenceTypeConstraint) == 0) return 2;
        var identity = open.GetMethod("Identity")!;
        if (identity.ReturnType != t || !identity.ContainsGenericParameters || identity.IsGenericMethod) return 3;
        var arrayMethod = open.GetMethod("IdentityArray")!;
        var vector = arrayMethod.ReturnType;
        if (vector != t.MakeArrayType() || arrayMethod.GetParameters()[0].ParameterType != vector ||
            vector.GetElementType() != t || !vector.ContainsGenericParameters || vector.GetArrayRank() != 1 ||
            vector.FullName != null || vector.AssemblyQualifiedName != null) return 11;
        var matrix = open.GetMethod("IdentityMatrix")!.ReturnType;
        if (matrix != t.MakeArrayType(2) || matrix.GetArrayRank() != 2 || matrix.GetElementType() != t) return 12;
        try { Array.CreateInstance(t, 2); return 13; }
        catch (NotSupportedException) { }
        try { Array.CreateInstanceFromArrayType(matrix, new[] {2, 2}); return 14; }
        catch (NotSupportedException) { }
        try { open.MakeGenericType(typeof(int)); return 4; }
        catch (ArgumentException) { }
        var concrete = open.MakeGenericType(typeof(string));
        if (concrete != typeof(Box<string>)) return 5;
        var def = concrete.GetMethod("Echo")!;
        var u = def.GetGenericArguments()[0];
        if (!def.IsGenericMethodDefinition || !u.IsGenericMethodParameter || u == t ||
            u.DeclaringMethod != def || def.ReturnType != u || def.GetParameters()[1].ParameterType != u) return 6;
        try { def.Invoke(null, new object[] { "host", 5 }); return 7; }
        catch (InvalidOperationException) { }
        try { def.MakeGenericMethod(typeof(string)); return 8; }
        catch (ArgumentException) { }
        var closed = def.MakeGenericMethod(typeof(int));
        if (!closed.IsGenericMethod || closed.IsGenericMethodDefinition || closed.ContainsGenericParameters ||
            closed.GetGenericMethodDefinition() != def || closed.ReturnType != typeof(int)) return 9;
        return (int)closed.Invoke(null, new object[] { "host", 12 })! == 12 ? 0 : 10;
    }
}
"#, "");
}

#[test]
fn reflection_unboxes_interface_receivers_and_copies_back_ref_out_parameters() {
    run(r#"
using System;
using System.Reflection;

interface IStep { int Step(int amount); }
class Base
{
    public virtual int Next() => 5;
}
class Derived : Base { }
struct Counter : IStep
{
    public int Value;
    public int Step(int amount) => Value += amount;
}

class Program
{
    public static int? Update(ref int n, out string s, int? seed)
    {
        s = "changed";
        n += 3;
        return seed + n;
    }

    public static void Fault() => throw new ArgumentException();

    static int Main()
    {
        object boxed = new Counter();
        var step = typeof(IStep).GetMethod("Step")!;
        if ((int)step.Invoke(boxed, new object[] { 9 })! != 9 || ((Counter)boxed).Value != 9) return 1;
        try { step.Invoke("wrong", new object[] { 2 }); return 2; }
        catch (TargetException) { }
        var update = typeof(Program).GetMethod("Update")!;
        var ps = update.GetParameters();
        if (!ps[0].ParameterType.IsByRef || !ps[1].IsOut || ps[1].Name != "s" ||
            update.ReturnParameter.Position != -1 || update.ReturnParameter.ParameterType != typeof(int?)) return 8;
        var inherited = typeof(Derived).GetMethod("Next")!;
        var originalMethod = typeof(Base).GetMethod("Next")!;
        if (inherited.DeclaringType != typeof(Base) || inherited.ReflectedType != typeof(Derived) ||
            inherited.Equals(originalMethod) || !inherited.Equals(typeof(Derived).GetMethod("Next")) ||
            inherited.GetBaseDefinition() != originalMethod || (int)inherited.Invoke(new Derived(), null)! != 5) return 9;
        object original = 4;
        object?[] args = { original, null, 8 };
        if ((int)update.Invoke(null, args)! != 15 || (int)args[0]! != 7 ||
            (int)original != 4 || (string)args[1]! != "changed") return 3;
        args[2] = null;
        if (update.Invoke(null, args) != null || (int)args[0]! != 10) return 4;
        var fault = typeof(Program).GetMethod("Fault")!;
        try { fault.Invoke(null, null); return 5; }
        catch (TargetInvocationException e) { if (e.InnerException is not ArgumentException) return 6; }
        try { fault.Invoke(null, BindingFlags.DoNotWrapExceptions, null, null, null); return 7; }
        catch (ArgumentException) { }
        return 0;
    }
}
"#, "");
}

#[test]
fn interface_maps_use_runtime_dispatch_and_preserve_the_reflected_type() {
    reference(r#"
using System;
using System.Reflection;
interface IMapper<T> {
    int Count(T t);
    T Copy(T t) => t;
    T Select<U>(U tag, T value);
    static abstract int Add(int x);
    static int Helper() => 100;
}
class Base<T> : IMapper<T> {
    public virtual int Count(T t) => 3;
    public T Select<U>(U tag, T value) => value;
    public static int Add(int x) => x + 7;
}
class Child : Base<int> {
    public override int Count(int x) => x + 1;
    public new static int Add(int x) => x - 7;
}
interface ISecret { int Key(); }
struct Secret : ISecret { int ISecret.Key() => 42; }

class Program {
    static int Main() {
        var t = typeof(Child);
        var iface = typeof(IMapper<int>);
        var map = t.GetInterfaceMap(iface);
        GC.Collect();
        if (map.InterfaceType != iface || map.TargetType != t ||
            map.TargetMethods.Length != 4 || map.InterfaceMethods.Length != 4) return 1;
        var child = new Child();
        int flags = 0;
        for (int i = 0; i < map.TargetMethods.Length; i++) {
            var a = map.InterfaceMethods[i];
            var b = map.TargetMethods[i];
            if (a.DeclaringType != iface || a.ReflectedType != iface || a.Name != b.Name) return 2;
            if (a.Name == "Count") {
                if (b.DeclaringType != t || (int)b.Invoke(child, new object[]{ 11 }) != 12) return 3;
                flags |= 1;
            } else if (a.Name == "Copy") {
                if (b.DeclaringType != iface || b.ReflectedType != iface ||
                    (int)b.Invoke(child, new object[]{ 17 }) != 17) return 4;
                flags |= 2;
            } else if (a.Name == "Select") {
                if (b.DeclaringType != typeof(Base<int>) || b.ReflectedType != t ||
                    !a.IsGenericMethodDefinition || !b.IsGenericMethodDefinition) return 5;
                var closed = b.MakeGenericMethod(typeof(string));
                if (closed.ReflectedType != t) return 6;
                var def = closed.GetGenericMethodDefinition();
                if (def.ReflectedType != typeof(Base<int>) || def != typeof(Base<int>).GetMethod("Select")) return 16;
                if ((int)closed.Invoke(child, new object[]{ "tag", 19 }) != 19) return 17;
                flags |= 4;
            } else if (a.Name == "Add") {
                if (!a.IsStatic || b.DeclaringType != typeof(Base<int>) ||
                    (int)b.Invoke(null, new object[]{ 20 }) != 27) return 7;
                flags |= 8;
            }
        }
        if (flags != 15) return 8;
        var secret = typeof(Secret).GetInterfaceMap(typeof(ISecret));
        if (secret.TargetMethods.Length != 1 || !secret.TargetMethods[0].IsPrivate ||
            (int)secret.TargetMethods[0].Invoke(new Secret(), null) != 42) return 9;
        var again = t.GetInterfaceMap(iface);
        if (again.TargetMethods == map.TargetMethods || again.InterfaceMethods == map.InterfaceMethods ||
            again.TargetMethods[0] != map.TargetMethods[0]) return 10;
        try { t.GetInterfaceMap(null); return 11; } catch (ArgumentNullException) {}
        try { t.GetInterfaceMap(t); return 12; } catch (ArgumentException) {}
        try { t.GetInterfaceMap(typeof(ISecret)); return 13; } catch (ArgumentException) {}
        try { iface.GetInterfaceMap(iface); return 14; } catch (ArgumentException) {}
        try { typeof(int[]).GetInterfaceMap(typeof(System.Collections.Generic.IList<int>)); return 15; }
        catch (ArgumentException) {}
        return 0;
    }
}
"#);
}

#[test]
fn interface_queries_resolve_open_bases_and_transitive_constraints() {
    reference(r#"
using System;
using System.Reflection;
namespace Tags {
    interface IRoot {}
    interface ILeft : IRoot {}
    interface IRight : IRoot {}
    interface ILabel<T> {}
    class Base<T> : ILabel<T>, ILeft {}
    class Leaf<T> : Base<T>, IRight {}
    class Both : Leaf<int>, ILabel<string> {}
    class Constraints<A,B,C> where A : ILeft, IRight where B : A where C : struct {}
}
class Program {
    static int Main() {
        var t = typeof(Tags.Leaf<int>);
        if (t.GetInterfaces().Length != 4 || t.GetInterface("IRoot") != typeof(Tags.IRoot) ||
            t.GetInterface("Tags.ilabel`1", true) != typeof(Tags.ILabel<int>) ||
            t.GetInterface("tags.ILeft", true) != null || t.GetInterface("ileft") != null) return 1;
        try { typeof(Tags.Both).GetInterface("ILabel`1"); return 2; }
        catch (AmbiguousMatchException) {}
        try { t.GetInterface(null, false); return 3; } catch (ArgumentNullException) {}
        var open = typeof(Tags.Leaf<>);
        var p = open.GetGenericArguments()[0];
        var i = open.GetInterface("ILabel`1");
        if (i == null || i.GetGenericTypeDefinition() != typeof(Tags.ILabel<>) ||
            i.GetGenericArguments()[0] != p || open.BaseType.GetGenericArguments()[0] != p) return 4;
        var q = typeof(Tags.Constraints<,,>).GetGenericArguments();
        if (q[0].GetInterfaces().Length != 3 || q[1].GetInterfaces().Length != 3 ||
            q[1].GetInterface("IRoot") != typeof(Tags.IRoot) || q[2].BaseType != typeof(ValueType) ||
            q[0].BaseType != typeof(object) || q[1].BaseType != typeof(object)) return 5;
        try { q[0].GetInterfaceMap(typeof(Tags.IRoot)); return 6; }
        catch (InvalidOperationException) {}
        if (typeof(int[]).GetInterface("IList`1") != typeof(System.Collections.Generic.IList<int>)) return 7;
        return 0;
    }
}
"#);
}

#[test]
fn inherited_fields_respect_visibility_hiding_and_ambiguity() {
    reference(r#"
using System;
using System.Reflection;
interface IFirst { const int Number = 1; }
interface ISecond { const int Number = 2; }
class Base<T> {
    public int Hidden = 7;
    public T Data;
    public static int Count = 5;
    private static int Private = 9;
    protected static int Protected = 3;
}
class Child : Base<string>, IFirst, ISecond {
    public new string Hidden = "here";
    public int Score = 2;
    public int score = 3;
}
class Program {
    static int Main() {
        var t = typeof(Child);
        var decl = typeof(Base<string>);
        var obj = new Child();
        var data = t.GetField("Data");
        var other = decl.GetField("Data");
        if (data.DeclaringType != decl || data.ReflectedType != t || data.FieldType != typeof(string) ||
            data == other || data != t.GetField("Data")) return 1;
        data.SetValue(obj, "field");
        GC.Collect();
        if ((string)other.GetValue(obj) != "field") return 2;
        if (typeof(Base<>).GetField("Data").FieldType != typeof(Base<>).GetGenericArguments()[0]) return 3;
        const BindingFlags both = BindingFlags.Public | BindingFlags.Instance;
        if (t.GetFields(both).Length != 5 || t.GetFields(both | BindingFlags.DeclaredOnly).Length != 3 ||
            t.GetField("Hidden").DeclaringType != t) return 4;
        const BindingFlags flat = BindingFlags.Static | BindingFlags.FlattenHierarchy;
        if (t.GetField("Count", BindingFlags.Public | BindingFlags.Static) != null ||
            t.GetField("Private", flat | BindingFlags.NonPublic) != null ||
            (int)t.GetField("Protected", flat | BindingFlags.NonPublic).GetValue(null) != 3) return 5;
        t.GetField("Count", flat | BindingFlags.Public).SetValue(null, 19);
        if (Base<string>.Count != 19) return 6;
        try { t.GetField("SCORE", both | BindingFlags.IgnoreCase); return 7; } catch (AmbiguousMatchException) {}
        try { t.GetField("Number", flat | BindingFlags.Public); return 8; } catch (AmbiguousMatchException) {}
        try { t.GetField(null); return 9; } catch (ArgumentNullException) {}
        try { t.GetMethod(null); return 10; } catch (ArgumentNullException) {}
        try { t.GetProperty(null); return 11; } catch (ArgumentNullException) {}
        return 0;
    }
}
"#);
}

#[test]
fn runtime_handles_rebind_generic_owners_and_survive_managed_calls() {
    reference(r#"
using System;
using System.Reflection;
class Box<T> {
    public T Value;
    public static int Count;
    public U Select<U>(U value) => value;
}
class Derived : Box<string> {}
class Program {
    public static int Add(int n) => n + 4;
    public static int Number;
    static RuntimeMethodHandle Echo(RuntimeMethodHandle m) { GC.Collect(); return m; }
    static RuntimeFieldHandle Echo(RuntimeFieldHandle f) { GC.Collect(); return f; }
    static unsafe int Main() {
        var add = typeof(Program).GetMethod("Add");
        var number = typeof(Program).GetField("Number");
        var m = Echo(add.MethodHandle);
        var f = Echo(number.FieldHandle);
        if (MethodBase.GetMethodFromHandle(m) != add || FieldInfo.GetFieldFromHandle(f) != number) return 1;
        if (number.Module != typeof(Program).Module || number.IsCollectible ||
            number.GetHashCode() != FieldInfo.GetFieldFromHandle(f).GetHashCode()) return 2;
        if (m.Value == IntPtr.Zero || f.Value == IntPtr.Zero ||
            RuntimeMethodHandle.FromIntPtr(m.Value) != m || RuntimeFieldHandle.FromIntPtr(f.Value) != f) return 3;
        var ptr = (delegate* managed<int,int>)(void*)m.GetFunctionPointer();
        if (ptr(13) != 17) return 4;
        var ctor = typeof(Program).GetConstructor(Type.EmptyTypes);
        if (MethodBase.GetMethodFromHandle(ctor.MethodHandle) != ctor) return 5;
        var def = typeof(Box<>).GetMethod("Select");
        var method = def.MakeGenericMethod(typeof(int));
        var target = (MethodInfo)MethodBase.GetMethodFromHandle(method.MethodHandle, typeof(Derived).TypeHandle);
        if (target.DeclaringType != typeof(Box<string>) || target.ReflectedType != typeof(Derived) ||
            target.IsGenericMethodDefinition || target.ContainsGenericParameters ||
            (int)target.Invoke(new Derived(), new object[]{ 19 }) != 19) return 6;
        var data = typeof(Box<string>).GetField("Value");
        var exact = FieldInfo.GetFieldFromHandle(data.FieldHandle, typeof(Box<string>).TypeHandle);
        if (exact.DeclaringType != typeof(Box<string>) || exact.FieldType != typeof(string)) return 7;
        try { MethodBase.GetMethodFromHandle(def.MethodHandle); return 8; } catch (ArgumentException) {}
        try { FieldInfo.GetFieldFromHandle(data.FieldHandle); return 9; } catch (ArgumentException) {}
        try { MethodBase.GetMethodFromHandle(m, typeof(string).TypeHandle); return 10; } catch (ArgumentException) {}
        try { FieldInfo.GetFieldFromHandle(f, typeof(string).TypeHandle); return 11; } catch (ArgumentException) {}
        try { FieldInfo.GetFieldFromHandle(default); return 12; } catch (ArgumentException) {}
        try { MethodBase.GetMethodFromHandle(default); return 13; } catch (ArgumentException) {}
        return 0;
    }
}
"#);
}

#[test]
fn type_assignability_distinguishes_elements_boxing_and_generic_constraints() {
    reference(r#"
using System;
interface I {}
class Parent : I {}
class Bound<TBase, TEnum, TValue, TDerived>
    where TBase : Parent where TEnum : Enum where TValue : struct where TDerived : TBase {}
enum Key : uint { Zero }
class Test {
    static int Main() {
        var b = typeof(byte);
        var s = typeof(sbyte);
        var word = typeof(ushort);
        if (!s.MakePointerType().IsAssignableFrom(b.MakePointerType()) ||
            !s.MakeByRefType().IsAssignableFrom(b.MakeByRefType()) ||
            !typeof(uint[]).IsAssignableFrom(typeof(Key[])) || s.IsAssignableFrom(b)) return 1;
        if (word.MakeByRefType().IsAssignableFrom(typeof(char).MakeByRefType()) ||
            b.MakePointerType().IsAssignableFrom(b.MakeByRefType()) ||
            b.MakePointerType().MakePointerType().IsAssignableFrom(s.MakePointerType().MakePointerType()) ||
            b.MakePointerType().MakeArrayType().IsAssignableFrom(s.MakePointerType().MakeArrayType())) return 2;
        if (!typeof(object).MakeByRefType().IsAssignableFrom(typeof(string).MakeByRefType()) ||
            typeof(object).MakeByRefType().IsAssignableFrom(typeof(int).MakeByRefType())) return 3;
        if (!typeof(int?).IsAssignableFrom(typeof(int)) || !typeof(Key).IsAssignableTo(typeof(Key?)) ||
            typeof(int).IsAssignableFrom(typeof(int?)) || typeof(uint?).IsAssignableFrom(typeof(int)) ||
            typeof(int?[]).IsAssignableFrom(typeof(int[])) || typeof(Key?).IsAssignableFrom(typeof(uint))) return 4;
        var args = typeof(Bound<,,,>).GetGenericArguments();
        if (!args[1].IsEnum || !args[1].IsValueType || args[1].IsClass || !args[2].IsValueType ||
            args[2].IsEnum || args[2].IsClass || !args[0].IsClass) return 5;
        if (!typeof(Enum).IsAssignableFrom(args[1]) || !typeof(ValueType).IsAssignableFrom(args[2]) ||
            !typeof(I).IsAssignableFrom(args[3]) || !args[0].IsAssignableFrom(args[3]) ||
            args[3].IsAssignableFrom(args[0]) || typeof(Key).IsAssignableFrom(args[1])) return 6;
        if (args[1].BaseType != typeof(Enum) || !args[1].IsSubclassOf(typeof(Enum)) ||
            !args[1].IsSubclassOf(typeof(ValueType)) || typeof(ValueType).IsAssignableFrom(args[1])) return 7;
        if (args[2].BaseType != typeof(ValueType) || !args[2].IsSubclassOf(typeof(ValueType)) ||
            args[2].IsSubclassOf(typeof(Enum)) || !args[2].IsAssignableTo(typeof(object))) return 8;
        if (args[3].BaseType != typeof(object) || args[3].IsSubclassOf(typeof(Parent)) ||
            !typeof(Parent).IsAssignableFrom(args[3]) || !args[0].IsSubclassOf(typeof(Parent))) return 9;
        if (!typeof(Enum).IsClass || typeof(Enum).IsEnum || typeof(Enum).IsValueType ||
            !typeof(Enum).IsSubclassOf(typeof(ValueType)) || !typeof(Key).IsEnum || !typeof(Key).IsValueType) return 10;
        return 0;
    }
}
"#);
}

#[test]
fn type_reflection_preserves_custom_types_and_method_constraints() {
    reference(r#"
using System;
using System.Reflection;

sealed class Wrapper : TypeDelegator {
    public Wrapper() : base(typeof(string)) {}
    protected override bool IsValueTypeImpl() => true;
    public override bool IsEnum => true;
    public override Type AsType() => typeof(int);
}
class Test {
    public static void Choose<T, U, V, R, S>() where T : Enum where U : struct where V : IDisposable
        where R : class, IDisposable where S : R {}
    static int Main() {
        var args = typeof(Test).GetMethod(nameof(Choose)).GetGenericArguments();
        if (!args[0].IsEnum || !args[0].IsValueType || args[0].IsClass ||
            !typeof(Enum).IsAssignableFrom(args[0])) return 1;
        if (args[1].IsEnum || !args[1].IsValueType || args[1].IsClass ||
            !typeof(ValueType).IsAssignableFrom(args[1])) return 2;
        if (args[2].IsInterface || args[2].IsValueType || !args[2].IsClass ||
            args[2].BaseType != typeof(object) || !typeof(IDisposable).IsAssignableFrom(args[2])) return 3;
        if (!typeof(IDisposable).IsInterface || typeof(IDisposable).IsClass ||
            !typeof(IDisposable).IsSubclassOf(typeof(object))) return 4;
        Type wrapper = new Wrapper();
        if (!wrapper.IsEnum || !wrapper.IsValueType || wrapper.IsClass) return 5;
        if (!typeof(string).IsAssignableFrom(wrapper) || typeof(int).IsAssignableFrom(wrapper)) return 6;
        TypeInfo info = (TypeInfo)wrapper;
        if (!typeof(int).GetTypeInfo().IsAssignableFrom(info) ||
            typeof(string).GetTypeInfo().IsAssignableFrom(info)) return 7;
        if (typeof(string).IsSubclassOf(new TypeDelegator(typeof(object))) ||
            typeof(string).IsAssignableFrom((Type)null)) return 8;
        try { typeof(string).IsSubclassOf(null); return 9; } catch (ArgumentNullException) {}
        if (args[4].BaseType != args[3] || !args[4].IsSubclassOf(args[3]) ||
            !args[3].IsAssignableFrom(args[4]) || !typeof(IDisposable).IsAssignableFrom(args[4])) return 10;
        return 0;
    }
}
"#);
}

#[test]
fn element_covariance_requires_a_reference_constraint_without_boxing() {
    reference(r#"
using System;
interface I {}
class Parent : I {}
interface Read<out T> {}
interface Write<in T> {}
class Shape<T, U, V, W, X, Y, Z> where T : class where U : T where V : I
    where W : class, I where X : Parent where Y : X where Z : Enum {}
class Test {
    static bool Ref(Type t) {
        return typeof(object[]).IsAssignableFrom(t.MakeArrayType())
            && typeof(object).MakeByRefType().IsAssignableFrom(t.MakeByRefType())
            && typeof(Read<object>).IsAssignableFrom(typeof(Read<>).MakeGenericType(t))
            && typeof(Write<>).MakeGenericType(t).IsAssignableFrom(typeof(Write<object>));
    }
    static int Main() {
        Type[] a = typeof(Shape<,,,,,,>).GetGenericArguments();
        if (!Ref(a[0]) || !Ref(a[3]) || !Ref(a[4]) || !Ref(a[5])) return 1;
        if (!typeof(I[]).IsAssignableFrom(a[3].MakeArrayType()) ||
            !typeof(Parent[]).IsAssignableFrom(a[5].MakeArrayType()) ||
            !a[4].MakeByRefType().IsAssignableFrom(a[5].MakeByRefType())) return 2;
        foreach (Type t in new Type[] { a[1], a[2], a[6], typeof(int) }) {
            if (typeof(object[]).IsAssignableFrom(t.MakeArrayType()) ||
                typeof(object).MakeByRefType().IsAssignableFrom(t.MakeByRefType())) return 3;
            if (typeof(Read<object>).IsAssignableFrom(typeof(Read<>).MakeGenericType(t)) ||
                typeof(Write<>).MakeGenericType(t).IsAssignableFrom(typeof(Write<object>))) return 4;
        }
        if (!typeof(I).IsAssignableFrom(a[2]) || typeof(I[]).IsAssignableFrom(a[2].MakeArrayType()))
            return 5;
        return 0;
    }
}
"#);
}
