//! A host can turn proper tail calls off for the whole process, hence a test binary of its own.

#[path = "support/mode.rs"]
mod mode;
use lumen_js::Completion;
use mode::Mode;

#[test]
fn strict_recursion_overflows_and_every_caller_stays_in_the_trace() {
    lumen_js::set_tail_calls(false);
    for mode in [
        Mode::Bytecode,
        #[cfg(feature = "jit")]
        Mode::Hot,
        #[cfg(feature = "jit")]
        Mode::Eager,
    ] {
        let script = r#"
            'use strict';
            function forever(n) { return forever(n + 1); }
            let name = 'none';
            try { forever(0); } catch (e) { name = e.constructor.name; }
            function inner() { return new Error('here').stack; }
            function middle() { return inner(); }
            function outer() { return middle(); }
            let seen = 0;
            for (let i = 0; i < 300; i++) {
                const stack = outer();
                if (['inner', 'middle', 'outer'].every(f => stack.includes(f))) seen++;
            }
            name + ' ' + seen
        "#;
        match mode.engine(0).eval(script, false).unwrap() {
            Completion::Value(v) => assert_eq!(v, "RangeError 300", "{mode:?}"),
            Completion::Throw { name, message } => panic!("{mode:?}: {name}: {message}"),
        }
    }
}
