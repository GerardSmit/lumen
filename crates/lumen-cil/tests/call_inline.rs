//! A scalar wrapper can disappear while its final call remains a real call.
#[path = "support/dotnet.rs"]
mod dotnet;

#[test]
fn keep_the_inner_call_and_its_exception_edge() {
    let Some(dll) = dotnet::build("cil-call-inline", r#"
using System;
using System.Runtime.CompilerServices;
class P {
    static int Count;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Inner(int a, int b) {
        ++Count;
        if (b == 0) throw new Exception();
        return a / b;
    }
    static int Forward(int a, int b) => Inner(b + 1, a);
    static int After(int a, int b) => Inner(a, b) + 1;
    static int Main() {
        int n = Forward(2, 9);
        if (n != 5 || After(8, 2) != 5) return 1;
        try { Forward(0, 3); return 2; }
        catch (Exception) { return Count == 3 && n == 5 ? 0 : 3; }
    }
}
"#) else { return };
    for mode in ["off", "traces", "eager"] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_lumen-cil"))
            .arg(&dll).env("LUMEN_CIL_DISASM", "1").env("LUMEN_VM_JIT", mode)
            .output().unwrap();
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{mode}: {log}");
        if mode == "off" {
            assert!(log.contains("== P::After"), "{log}");
            assert!(log.contains("== P::Inner"), "{log}");
            assert!(!log.contains("== P::Forward"), "{log}");
        }
    }
}
