//! Return-buffer forwarding must preserve the lifetime of the returned value.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::{metadata::Universe, translate::translate, Runtime};

#[test]
fn forward_only_direct_unmanaged_results() {
    let Some(dll) = dotnet::build("cil-forward-result", r#"
using System.Runtime.CompilerServices;
struct Pair { public int A, B; }
struct Managed { public string Text; }
class P {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Pair Make(int a) => new Pair { A = a, B = a + 1 };
    static Pair Route(int a) => a > 0 ? Make(a) : Make(-a);
    static Pair Forward(int a) => Route(a);
    static Pair Preserve(int a) {
        var p = Make(a);
        p.B += Make(a + 5).B;
        return p;
    }
    static Managed Create(string s) => new Managed { Text = s };
    static Managed Keep(string s) => Create(s);
    static int Main() {
        var p = Forward(3);
        var q = Forward(-7);
        var r = Preserve(2);
        var s = Keep("abc");
        return p.A == 3 && p.B == 4 && q.A == 7 && q.B == 8 &&
               r.A == 2 && r.B == 11 && s.Text.Length == 3 ? 0 : 1;
    }
}
"#) else { return };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut rt = Runtime::new(universe);
    let def = rt.ts.universe.find_in(asm, "", "P").unwrap();
    let ty = rt.ts.type_from_def(def).unwrap();
    for (name, forwarded) in [("Forward", true), ("Route", true), ("Preserve", false), ("Keep", false)] {
        let m = rt.ts.ty(ty).methods.iter().copied().find(|&m| &*rt.ts.method(m).name == name).unwrap();
        let p = translate(&mut rt, m).unwrap();
        let takes = p.insns().any(|(_, i)| i.opcode() == lumen_cil::extops::TAKE);
        assert_ne!(takes, forwarded, "{name}: {}", p.disassemble());
    }
    assert_eq!(rt.run_entry(asm).unwrap(), 0);
}
