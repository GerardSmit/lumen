//! What waits for the compiler and what does not, read from the log of the JIT.

mod common;
use common::*;
use std::sync::Mutex;

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[test]
fn only_the_first_native_code_holds_up_the_program() {
    lumen_vm::bytecode::jit::set_log_sink(|line| LOG.lock().unwrap().push(line.to_owned()));
    let mut rt = rt();
    rt.sandbox();
    let src = r##"
        local seen = 0
        local function show(...) seen += select("#", ...) end
        @native
        local function f(n)
            for i = 1, n do show(i) end
            for i = 1, n do local j = i show(i) i = i * 100 show(i, j) end
        end
        for round = 1, 20000 do f(7) end
        return seen
    "##;
    let main = rt.load(src.as_bytes(), "=background").unwrap_or_else(|e| panic!("{}", e.message()));
    let result = rt.run_main(main, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(result.first().and_then(lumen_luau::Value::as_num), Some(560_000.0));
    let log = LOG.lock().unwrap();
    let built: Vec<&String> = log.iter().filter(|l| l.starts_with("[vm-jit] f: ") && l.contains(" instructions built in ")).collect();
    assert!(built.len() > 1, "its code was never replaced: {log:?}");
    assert!(!built[0].contains(", waited "), "{built:?}");
    assert!(built[1..].iter().all(|l| l.contains(", waited ")), "{built:?}");
}
