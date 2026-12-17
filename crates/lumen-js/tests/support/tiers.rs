#[path = "mode.rs"]
mod mode;

use lumen_js::{Completion, Engine};
use mode::Mode;

pub fn run(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source, false).expect("evaluate") {
        Completion::Value(value) => value,
        Completion::Throw { name, message } => panic!("{name} {message}"),
    }
}

pub fn check(source: &str, expected: &str) {
    for (mode, threshold) in [
        (Mode::Interp, 0),
        (Mode::Bytecode, 0),
        (Mode::Bytecode, 3),
        #[cfg(feature = "jit")]
        (Mode::Hot, 0),
        #[cfg(feature = "jit")]
        (Mode::Eager, 0),
    ] {
        let got = run(&mut mode.engine(threshold), source);
        assert_eq!(got, expected, "{mode:?} threshold {threshold}");
    }
}
