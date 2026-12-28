//! `Runtime::set_heap_limit` and natives on their short way. The limit sees what strings take only with
//! `ClassAlloc` as the global allocator, so this is a binary of its own.

use lumen_common::fastalloc::ClassAlloc;
use lumen_luau::Runtime;

#[global_allocator]
static ALLOC: ClassAlloc = ClassAlloc;

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    #[op]
    pub fn grow(n: f64) -> String {
        format!("{n}{}", "x".repeat(4096))
    }
}

#[test]
fn a_heap_limit_stops_a_loop_of_leaf_calls() {
    let mut rt = Runtime::new();
    lumen_luau::bind::install_module::<leaf::Module>(&mut rt, Some("leaf")).unwrap();
    rt.set_heap_limit(32 << 20);
    let src = "local keep = {} for i = 1, 100000 do local r = leaf.grow(i) keep[i] = r end";
    let chunk = rt.load(src.as_bytes(), "=grow").unwrap_or_else(|e| panic!("{}", e.message()));
    let failure = rt.run_main(chunk, &[]).unwrap_err();
    assert_eq!(failure.message(), "not enough memory");
}
