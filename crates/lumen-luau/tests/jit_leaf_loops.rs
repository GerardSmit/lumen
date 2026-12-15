//! Keep this test in its own process because the embedding policy is process-wide.
mod common;

use common::{check, n, rt};
use lumen_luau::debugger::proto_of;
use lumen_vm::bytecode::jit::{supported, JitMode};

#[test]
fn host_can_select_leaf_loops_for_luau() {
    JitMode::set_process_default(Some(JitMode::LeafLoops));
    let mut rt = rt();
    if supported(&rt) {
        for (expr, eligible) in [("i", true), ("math.abs(i)", false)] {
            let src = format!("local s = 0 for i = 1, 10000 do s += {expr} end return s");
            let f = rt.load(src.as_bytes(), "=leaf").unwrap();
            let proto = proto_of(&f).unwrap();
            let got = rt.run_main(f, &[]).unwrap();
            check(&got, &[n(50_005_000.0)]);
            assert_eq!(proto.jit.has_code(), eligible, "{expr}");
        }
    }
    JitMode::set_process_default(None);
}
