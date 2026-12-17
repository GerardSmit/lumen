//! One process-local mode override for this test binary.
mod common;

use common::*;
use lumen_luau::{debugger::proto_of, Value};
use lumen_vm::bytecode::NumericLeaf;
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::JitMode;

#[test]
fn interpreter_numeric_calls_can_switch_to_metamethods_and_back() {
    #[cfg(feature = "jit")]
    JitMode::set_process_default(Some(JitMode::Off));
    let mut rt = rt();
    let src = br#"
        local function add(a, b) return a + b end
        local calls = 0
        local t = setmetatable({}, {__add = function(_, x)
            calls += 1
            return x + 20
        end})
        local total = 0
        for i = 1, 2000 do total += add(i, 1) end
        local mm = add(t, 22)
        local ok = pcall(add, 1)
        local extra = add(3, 5, "unused")
        local function product(n)
            if n <= 0 then return 1 end
            return n * product(n - 1)
        end
        local old = product
        local sum = 0
        for i = 1, 1500 do sum += product(5) end
        product = function(x) calls += 1 return x + 7 end
        local replaced = old(3)
        return total, mm, calls, ok, extra, sum, replaced
    "#;
    let f = rt
        .load(src, "=numeric")
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let p = proto_of(&f).unwrap();
    let got = rt
        .run_main(f, &[])
        .unwrap_or_else(|e| panic!("{}", e.message()));
    check(
        &got,
        &[
            n(2_003_000.0),
            n(42.0),
            n(2.0),
            Value::Bool(false),
            n(8.0),
            n(180_000.0),
            n(27.0),
        ],
    );
    let add = p.protos.iter().find(|p| &*p.name == "add").unwrap();
    #[cfg(feature = "jit")]
    assert!(!add.jit.has_code());
    assert!(NumericLeaf::prepare(add, 2).is_some());
    #[cfg(feature = "jit")]
    JitMode::set_process_default(None);
}
