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

/// An engine of every tier, and what to call it when a test fails.
pub fn engines() -> impl Iterator<Item = (String, Engine)> {
    [
        (Mode::Interp, 0),
        (Mode::Bytecode, 0),
        (Mode::Bytecode, 3),
        #[cfg(feature = "jit")]
        (Mode::Hot, 0),
        #[cfg(feature = "jit")]
        (Mode::Eager, 0),
    ]
    .into_iter()
    .map(|(mode, threshold)| (format!("{mode:?} threshold {threshold}"), mode.engine(threshold)))
}

/// Runs `source` on every tier, with the stack that a program has.
pub fn check(source: &str, expected: &str) {
    let all = || {
        for (name, mut engine) in engines() {
            assert_eq!(run(&mut engine, source), expected, "{name}");
        }
    };
    std::thread::scope(|s| {
        let thread = std::thread::Builder::new().stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE);
        if let Err(e) = thread.spawn_scoped(s, all).unwrap().join() {
            std::panic::resume_unwind(e);
        }
    });
}
