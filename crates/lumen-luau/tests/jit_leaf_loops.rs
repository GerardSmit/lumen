//! Keep this test in its own process because the embedding policy is process-wide.
mod common;

use common::{check, n, rt};
use lumen_luau::debugger::proto_of;
use lumen_vm::bytecode::jit::{supported, JitMode};

#[test]
fn host_can_select_loop_policies_for_luau() {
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
        // Calls outside and on a rare side path no longer disqualify the loop.
        JitMode::set_process_default(Some(JitMode::Traces));
        let src = b"
            local s = math.abs(-1)
            for i = 1, 10000 do
                s += i
                if i == 6000 then s = math.abs(s) + 10 end
            end
            return math.abs(s)
        ";
        let f = rt.load(src, "=trace").unwrap();
        let proto = proto_of(&f).unwrap();
        check(&rt.run_main(f, &[]).unwrap(), &[n(50_005_011.0)]);
        assert!(proto.jit.has_code());
        assert!(proto.tier.ticks.get() < 5000);
    }
    JitMode::set_process_default(None);
}
