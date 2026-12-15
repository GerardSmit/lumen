//! Final frame sizes come from translated operands, including language extensions.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::{metadata::Universe, translate::translate, Runtime};

#[test]
fn tiny_methods_use_their_actual_registers() {
    let Some(dll) = dotnet::build("cil-frame", r#"
class P {
    [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
    static int Twice(int x) => x + x;
    static int Wrap(int x) => Twice(x);
    static float Convert(int x) => (float)x;
    static int Main() => Wrap(2) == 4 && Convert(9) == 9 ? 0 : 1;
}
"#) else { return };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let mut rt = Runtime::new(universe);
    let def = rt.ts.universe.find_in(asm, "", "P").unwrap();
    let ty = rt.ts.type_from_def(def).unwrap();
    for name in ["Twice", "Convert", "Wrap"] {
        let m = rt.ts.ty(ty).methods.iter().copied().find(|&m| &*rt.ts.method(m).name == name).unwrap();
        let p = translate(&mut rt, m).unwrap();
        // Tiny IL headers reserve eight evaluation slots alone.
        assert!(p.max_stack < 8, "{name} uses {} slots", p.max_stack);
        if name == "Wrap" {
            assert!(p.insns().any(|(_, i)| i.op() == Some(lumen_vm::bytecode::Op::Call)));
        }
    }
    assert_eq!(rt.run_entry(asm).unwrap(), 0);
}
