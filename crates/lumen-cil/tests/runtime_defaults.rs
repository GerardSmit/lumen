//! Default interface dispatch, including combinations produced by separate
//! compilation that C# would reject in a single source assembly.
#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use cildec::{TableId, Token};
use std::time::Duration;

fn replace_interface(patch: &mut il::Fixture, class: &str, replacement: &str) {
    let t = patch.asm.find_type("", class).unwrap();
    let marker = Token::new(TableId::TypeDef, patch.asm.find_type("", "IMarker").unwrap());
    let target = patch.asm.find_type("", replacement).unwrap();
    let tables = patch.asm.metadata().tables();
    let rid = (1..=tables.row_count(TableId::InterfaceImpl)).find(|&rid| {
        let row = tables.interface_impl(rid).unwrap();
        row.class.get() == t && row.interface == marker
    }).unwrap();
    // Both indices are two bytes in this small image. TypeDefOrRef uses
    // tag zero for a TypeDef. Leave all method bodies and overrides intact.
    let bytes = tables.row_bytes(TableId::InterfaceImpl, rid).unwrap();
    assert_eq!(bytes.len(), 4);
    let offset = patch.offset(bytes) + 2;
    patch.image[offset..offset + 2].copy_from_slice(&u16::try_from(target << 2).unwrap().to_le_bytes());
}

#[test]
fn invoke_wraps_dispatch_failures_after_binding_and_preserves_receiver_semantics() {
    let Some(dll) = dotnet::build("cil-interface-defaults", r#"
using System;
using System.Reflection;
using System.Runtime;
using System.Runtime.CompilerServices;

interface IBase { int Read(int n) => 10 + n; }
interface IMarker : IBase {}
interface IRequired : IBase { abstract int IBase.Read(int n); }
interface ILeft : IBase { int IBase.Read(int n) => 20 + n; }
interface IRight : IBase { int IBase.Read(int n) => 30 + n; }
interface IResolved : ILeft, IRight { int IBase.Read(int n) => 40 + n; }
class Missing : IMarker {}
class Conflict : ILeft, IMarker {}
class Resolved : IResolved {}
class Own : IResolved { public int Read(int n) => 50 + n; }
struct Plain : IBase {}
struct Counter : IBase {
    public int State;
    public int Read(int n) => State += n;
}

class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Call(IBase x) => x.Read(1);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Bound(IBase x) {
        Func<int,int> f = x.Read;
        return f(1);
    }

    static int Main() {
        MethodInfo read = typeof(IBase).GetMethod("Read");
        object[] args = { 1 };
        if ((int)read.Invoke(new Plain(), args) != 11) return 1;
        if ((int)read.Invoke(new Resolved(), args) != 41) return 2;
        if ((int)read.Invoke(new Own(), args) != 51) return 3;
        object boxed = new Counter { State = 60 };
        if ((int)read.Invoke(boxed, args) != 61 || ((Counter)boxed).State != 61) return 4;
        var absent = new Missing();
        try { read.Invoke(absent, null); return 5; }
        catch (TargetParameterCountException) {}
        try { read.Invoke(absent, new object[] { "wrong" }); return 6; }
        catch (ArgumentException) {}
        try { read.Invoke(absent, args); return 7; }
        catch (TargetInvocationException e) when (e.InnerException is EntryPointNotFoundException) {}
        try { read.Invoke(absent, BindingFlags.DoNotWrapExceptions, null, args, null); return 8; }
        catch (EntryPointNotFoundException) {}
        try { Call(absent); return 9; }
        catch (EntryPointNotFoundException) {}
        var conflict = new Conflict();
        try { read.Invoke(conflict, args); return 10; }
        catch (TargetInvocationException e) when (e.InnerException is AmbiguousImplementationException) {}
        try { Call(conflict); return 11; }
        catch (AmbiguousImplementationException) {}
        try { Bound(conflict); return 12; }
        catch (AmbiguousImplementationException) {}
        return Call(new Resolved()) == 41 && Bound(new Own()) == 51 ? 0 : 13;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    replace_interface(&mut patch, "Missing", "IRequired");
    replace_interface(&mut patch, "Conflict", "IRight");
    let file = patch.save("defaults");
    for &mode in dotnet::MODES {
        let run = dotnet::run(&file, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}
