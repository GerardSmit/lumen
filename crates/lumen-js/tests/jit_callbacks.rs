//! Callbacks of array methods whose loops run as native code: each element has its callback called once,
//! whatever that gives.

use lumen_js::{bytecode::Tier, Completion, Engine};

/// Runs `source` with every hot function compiled where it gets hot, so that each run compiles the same.
fn run(source: &str) -> String {
    #[cfg(feature = "jit")]
    lumen_vm::bytecode::jit::JitMode::set_process_default(Some(lumen_vm::bytecode::jit::JitMode::On));
    let mut engine = Engine::new();
    engine.set_tier(Tier::Bytecode);
    engine.set_tier_threshold(0);
    match engine.eval(source, false).unwrap() {
        Completion::Value(value) => value,
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

#[test]
fn a_callback_that_gives_unlike_things_runs_once_for_each_element() {
    let bodies = [
        "x === 2 ? [x] : 0",
        "x === 2 && late ? [x] : 0",
        "x === 2 ? (late ? [x] : {}) : 0",
        "x === 2 ? [x] : late ? 0 : 1",
        "late && x === 1 ? 1 : x === 2 ? { x } : 0",
        "x === 3 ? { x } : x === 2 ? [x] : 'text'",
    ];
    for body in bodies {
        for method in ["filter", "map", "forEach", "flatMap"] {
            for from in [0, 250, 900] {
                let source = format!(
                    "let calls = 0, late = false, wrong = 0;
                    const list = [3, 1, 2];
                    function round() {{
                        calls = 0;
                        const f = (x) => {{ calls++; return {body}; }};
                        list.{method}(f);
                        if (calls !== 3) wrong++;
                    }}
                    for (let i = 0; i < 1500; i++) {{ late = i > {from}; round(); }}
                    wrong"
                );
                assert_eq!(run(&source), "0", "{method} with {body}, late from {from}");
            }
        }
    }
}

/// Each call has the function in it once more: the compiler has to stop placing it in itself.
#[test]
fn a_function_that_is_its_own_argument_compiles() {
    let source = "
        function product(m) {
            const Y = f => (x => x(x))(x => f(y => x(x)(y)));
            return Y(f => n => n ? n * f(n - 1) : 1)(m);
        }
        let last;
        for (let i = 0; i < 4000; i++) last = product(6);
        last";
    assert_eq!(run(source), "720");
}
