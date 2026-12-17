//! Differential checks for generic attribute identity, selection, activation
//! and metadata. Compile ordinary C# declarations against the host CoreLib.
#[path = "support/dotnet.rs"]
mod dotnet;

fn check(source: &str) {
    let Some(dll) = dotnet::build("cil-runtime-attributes", source) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), std::time::Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}\n{}", run.stdout, run.stderr);
    }
}

#[test]
fn closed_and_open_attribute_filters_and_different_providers() {
    check(r#"
using System;
using System.Reflection;

[assembly: Mark<int>(17), Mark<bool>(true)]
[module: Mark<int>(18)]

[AttributeUsage(AttributeTargets.All, AllowMultiple = true)]
sealed class MarkAttribute<T> : Attribute {
    public T Value;
    public MarkAttribute(T value) => Value = value;
}
[Mark<int>(19), Mark<bool>(false)]
class Subject {
    [Mark<int>(20)] public int Property { get; set; }
    [Mark<int>(21)] public int Field;
    [Mark<int>(22)] public void Work([Mark<int>(23)] int value) { Field = value; }
    [Mark<int>(24)] public Subject() {}
}

class Program {
    static bool Has(ICustomAttributeProvider target, int expected) {
        if (!target.IsDefined(typeof(MarkAttribute<int>), true) ||
            target.IsDefined(typeof(MarkAttribute<string>), true)) return false;
        object[] a = target.GetCustomAttributes(typeof(MarkAttribute<int>), true);
        return a is MarkAttribute<int>[] && a.Length == 1 && ((MarkAttribute<int>)a[0]).Value == expected;
    }
    static int Main() {
        var t = typeof(Subject);
        if (t.Assembly.GetCustomAttribute<MarkAttribute<int>>().Value != 17) return 1;
        if (!t.Assembly.GetCustomAttribute<MarkAttribute<bool>>().Value) return 2;
        if (!Has(t.Assembly, 17) || !Has(t.Module, 18) || !Has(t, 19)) return 3;
        if (!Has(t.GetProperty("Property"), 20) || !Has(t.GetField("Field"), 21)) return 4;
        var m = t.GetMethod("Work");
        if (!Has(m, 22) || !Has(m.GetParameters()[0], 23)) return 5;
        if (!Has(t.GetConstructor(Type.EmptyTypes), 24)) return 6;
        if (t.GetCustomAttributes(typeof(MarkAttribute<>), true).Length != 2) return 7;
        if (!t.Assembly.IsDefined(typeof(MarkAttribute<>), true)) return 8;
        if (t.GetCustomAttribute<MarkAttribute<bool>>().Value) return 9;
        return 0;
    }
}
"#);
}

#[test]
fn usage_and_shadowing_are_applied_to_the_closed_type() {
    check(r#"
using System;
using System.Reflection;
[AttributeUsage(AttributeTargets.All)]
class TagAttribute<T> : Attribute {
    public int Id;
    public TagAttribute(int id) { Id = id; }
}
[AttributeUsage(AttributeTargets.All, Inherited = false)]
sealed class LocalAttribute<T> : Attribute {}
[AttributeUsage(AttributeTargets.All, AllowMultiple = true, Inherited = true)]
sealed class RepeatAttribute<T> : Attribute {}

[Tag<int>(1), Local<bool>, Repeat<int>]
class Base {
    [Tag<int>(4)] public virtual void Work() {}
}
[Tag<bool>(2), Repeat<int>]
class Child : Base {
    public override void Work() {}
}
[Tag<int>(3)]
class Leaf : Child {}

class Program {
    static int Main() {
        if (typeof(Child).IsDefined(typeof(TagAttribute<int>), false)) return 1;
        if (typeof(Child).GetCustomAttribute<TagAttribute<int>>(true).Id != 1) return 2;
        if (typeof(Leaf).GetCustomAttribute<TagAttribute<int>>(true).Id != 3) return 3;
        if (typeof(Leaf).GetCustomAttribute<TagAttribute<bool>>(true).Id != 2) return 4;
        if (typeof(Leaf).GetCustomAttributes(typeof(TagAttribute<>), true).Length != 2) return 5;
        if (typeof(Leaf).IsDefined(typeof(LocalAttribute<>), true)) return 6;
        if (typeof(Child).GetCustomAttributes(typeof(RepeatAttribute<int>), true).Length != 2) return 7;
        if (typeof(Child).GetMethod("Work").GetCustomAttribute<TagAttribute<int>>(true).Id != 4) return 8;
        return 0;
    }
}
"#);
}

#[test]
fn metadata_is_typed_and_does_not_invoke_user_code() {
    check(r#"
using System;
using System.Reflection;
using System.Collections.Generic;

enum Key : short { A = -301, B = 27 }
class Outer { public class Nested {} }
static class Counter { public static int Calls; }
[AttributeUsage(AttributeTargets.All, AllowMultiple = true)]
sealed class DataAttribute<T> : Attribute {
    public T Value;
    T other;
    public T Other { get => other; set { other = value; Counter.Calls++; } }
    public int Offset;
    public DataAttribute(T value) { Value = value; Counter.Calls++; }
}

[Data<Type>(typeof(Outer), Other = typeof(Outer.Nested), Offset = -11)]
[Data<Key>(Key.A, Other = Key.B)]
[Data<int[]>(new int[] { 4, -5 })]
class Target {}

class Program {
    static int Main() {
        Type t = typeof(Target);
        if (!t.IsDefined(typeof(DataAttribute<>), false)) return 1;
        var list = CustomAttributeData.GetCustomAttributes(t);
        int mask = 0;
        foreach (var item in list) {
            if (item.AttributeType == typeof(DataAttribute<Type>)) {
                if (item.Constructor.DeclaringType != item.AttributeType) return 2;
                var first = item.ConstructorArguments[0];
                if (first.ArgumentType != typeof(Type) || (Type)first.Value != typeof(Outer)) return 3;
                foreach (var n in item.NamedArguments) {
                    if (n.MemberName == "Other") {
                        if (n.IsField || n.TypedValue.ArgumentType != typeof(Type) ||
                            (Type)n.TypedValue.Value != typeof(Outer.Nested)) return 4;
                        mask |= 1;
                    } else if (n.MemberName == "Offset") {
                        if (!n.IsField || (int)n.TypedValue.Value != -11) return 5;
                        mask |= 2;
                    }
                }
            } else if (item.AttributeType == typeof(DataAttribute<Key>)) {
                var a = item.ConstructorArguments[0];
                if (a.ArgumentType != typeof(Key) || (short)a.Value != -301) return 6;
                if ((short)item.NamedArguments[0].TypedValue.Value != 27) return 7;
                mask |= 4;
            } else if (item.AttributeType == typeof(DataAttribute<int[]>)) {
                var values = (IList<CustomAttributeTypedArgument>)item.ConstructorArguments[0].Value;
                if (!values.IsReadOnly || values.Count != 2 || (int)values[1].Value != -5) return 8;
                mask |= 8;
            }
        }
        if (mask != 15 || Counter.Calls != 0) return 9;
        var data = t.GetCustomAttribute<DataAttribute<Type>>();
        if (Counter.Calls != 2 || data.Value != typeof(Outer) || data.Other != typeof(Outer.Nested) || data.Offset != -11) return 10;
        var key = t.GetCustomAttribute<DataAttribute<Key>>();
        if (key.Value != Key.A || key.Other != Key.B || Counter.Calls != 4) return 11;
        var arr = t.GetCustomAttribute<DataAttribute<int[]>>();
        if (arr.Value.Length != 2 || arr.Value[1] != -5 || Counter.Calls != 5) return 12;
        return 0;
    }
}
"#);
}
