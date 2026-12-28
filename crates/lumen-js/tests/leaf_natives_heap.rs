//! The heap budget counts what the process allocates through `ClassAlloc`, so this binary installs
//! it as the global allocator and holds one test.

use lumen_common::fastalloc::ClassAlloc;
use lumen_js::{Completion, Engine};

#[global_allocator]
static ALLOC: ClassAlloc = ClassAlloc;

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    #[op]
    pub fn grow(n: u32) -> String {
        format!("{n}{}", "x".repeat(1 << 16))
    }
}

#[test]
fn a_heap_limit_stops_a_loop_of_leaf_calls() {
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(|| {
            let mut engine = Engine::new();
            assert!(engine.define_module::<leaf::Module>().is_ok());
            engine.set_heap_limit(128 << 20);
            let script = "
                const keep = [];
                try {
                    while (keep.length < 10000) { const r = leaf.grow(keep.length); keep.push(r); }
                } catch (e) {
                    keep.length = 0;
                    e.name + ': ' + e.message;
                }";
            match engine.eval(script, false) {
                Ok(Completion::Value(text)) => {
                    assert_eq!(text, "RangeError: JavaScript heap out of memory")
                }
                _ => panic!("expected the catch block's value"),
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
