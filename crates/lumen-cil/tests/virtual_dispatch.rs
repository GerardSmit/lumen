//! Guarded dispatch and context-dependent extension operations in the interpreter and JIT.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

use lumen_cil::{metadata::Universe, Runtime, Value};

#[test]
fn polymorphic_and_boxed_receivers_guard_every_call() {
    let Some(dll) = dotnet::build("cil-dispatch", r#"
using System;
interface I { int Get(); }
class A : I {
    public virtual int Get() => 3;
    public virtual int Other() => 5;
}
class B : A {
    public override int Get() => 7;
    public override int Other() => 11;
}
class C : I { int I.Get() => 13; }
struct Counter : I {
    int value;
    public int Get() => ++value;
}
class P {
    static int Read(I item) => item.Get();
    static int Pair(A item) => item.Get() + item.Other();
    static int Main() {
        var a = new A();
        var b = new B();
        var c = new C();
        I counter = new Counter();
        for (int i = 1; i <= 100; ++i) {
            if (Read(a) != 3 || Read(b) != 7 || Read(c) != 13 || Read(counter) != i) return 1;
            if (Pair(a) != 8 || Pair(b) != 18) return 2;
        }
        try { Read(null!); return 3; } catch (NullReferenceException) {}
        return Read(b) == 7 ? 0 : 4;
    }
}
"#) else { return };
    for mode in ["off", "traces", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}

#[test]
fn warm_dispatch_reads_current_host_binding() {
    let Some(dll) = dotnet::build("cil-dispatch", r#"
class Base { public virtual int Get() => 1; }
class Item : Base { public override int Get() => 2; }
class P {
    static int Read(Base item) => item.Get();
    static int Main() => Read(new Item());
}
"#) else { return };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut rt = Runtime::new(universe);
    assert_eq!(rt.run_entry(asm).unwrap(), 2);
    let def = rt.ts.universe.find_in(asm, "", "Item").unwrap();
    let ty = rt.ts.type_from_def(def).unwrap();
    let method = rt.ts.ty(ty).methods.iter().copied().find(|&m| &*rt.ts.method(m).name == "Get").unwrap();
    rt.bind_method(method, |_, _| Ok(Value::i4(31)));
    assert_eq!(rt.run_entry(asm).unwrap(), 31);
}

#[test]
fn adjacent_static_helpers_stop_at_the_failing_initializer() {
    let Some(dll) = dotnet::build("cil-dispatch", r#"
using System;
class Broken {
    public static int Value;
    static Broken() { throw new Exception(); }
}
class P {
    static int source = 7, first, last = 9;
    static void Copy() {
        first = source;
        last = Broken.Value;
        first = last;
    }
    static int Main() {
        for (int i = 0; i < 2; ++i) {
            first = 0;
            try { Copy(); return 1; } catch (TypeInitializationException) {}
            if (first != 7 || last != 9) return 2;
        }
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}

#[test]
fn static_fields_observe_initialization_and_address_promotion() {
    let Some(dll) = dotnet::build("cil-dispatch", r#"
using System;
class Broken {
    public static int Value;
    static Broken() { throw new Exception(); }
}
class P {
    static int Number;
    static object Ref;
    static P() { Number = 4; Ref = new object(); }
    static int Main() {
        Number += 3;
        object first = Ref;
        if (Number != 7 || first == null) return 1;
        ref int n = ref Number;
        ref object o = ref Ref;
        n += 5;
        o = new object();
        if (Number != 12 || first == Ref) return 2;
        Ref = first;
        Number = 9;
        if (o != first || n != 9) return 3;
        for (int i = 0; i < 2; ++i) {
            try { return Broken.Value + 4; } catch (TypeInitializationException) {}
        }
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}
