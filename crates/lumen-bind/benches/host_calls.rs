//! What a call between a script and its host costs: the same natives, declared once, called in a
//! loop from JS, Python and Luau, and script functions called back from Rust.
//!
//! `cargo bench -p lumen-bind --bench host_calls [-- filter]` prints the time of one call, the loop
//! around it included (`empty loop` is that loop alone).

#[path = "../../lumen-js/benches/support/harness.rs"]
mod harness;

use harness::Bench;
use lumen_common::fastalloc::ClassAlloc;
use lumen_js::{Completion, Engine};
use lumen_luau::Runtime;
use lumen_py::Interp;

#[global_allocator]
static ALLOC: ClassAlloc = ClassAlloc;

#[lumen_bind::module(name = "host")]
pub mod host {
    use lumen_bind::{Callback, Data, NativeResult};

    #[op]
    pub fn add(a: f64, b: f64) -> f64 {
        a + b
    }

    #[op]
    pub fn text_len(s: &str) -> usize {
        s.len()
    }

    #[op]
    pub fn label(n: u32) -> &'static str {
        if n % 2 == 0 { "even" } else { "odd" }
    }

    #[op]
    pub fn total(items: Vec<f64>) -> f64 {
        items.iter().sum()
    }

    #[op]
    pub fn pair(n: f64) -> (f64, f64) {
        (n, n + 1.0)
    }

    /// Calls `f(i)` for each `i` below `n`.
    #[op]
    pub fn each(f: Callback<'_>, n: u32) -> NativeResult<()> {
        for i in 0..n {
            f.call(&[Data::Float(f64::from(i))])?;
        }
        Ok(())
    }

    #[class]
    pub struct Counter {
        n: f64,
    }

    #[methods]
    impl Counter {
        #[constructor]
        fn new() -> Counter {
            Counter { n: 0.0 }
        }

        #[getter]
        fn n(&self) -> f64 {
            self.n
        }

        fn bump(&mut self, by: f64) {
            self.n += by;
        }
    }
}

const CALLS: u64 = 10_000;

/// Name, then the statement to repeat in JS, Python and Luau (`i` counts, `text`, `items` and `c`
/// are set up before the loop).
const LOOPS: [(&str, [&str; 3]); 9] = [
    ("empty loop", ["x += i", "x += i", "x += i"]),
    ("numbers", ["x = host.add(x, i)", "x = host.add(x, i)", "x = host.add(x, i)"]),
    ("text argument", ["x += host.text_len(text)", "x += host.text_len(text)", "x += host.text_len(text)"]),
    ("text result", ["s = host.label(i)", "s = host.label(i)", "s = host.label(i)"]),
    ("list argument", ["x += host.total(items)", "x += host.total(items)", "x += host.total(items)"]),
    ("two results", ["s = host.pair(i)", "s = host.pair(i)", "s, x = host.pair(i)"]),
    ("method", ["c.bump(i)", "c.bump(i)", "c:bump(i)"]),
    ("property", ["x += c.n", "x += c.n", "x += c.n"]),
    ("script callback", ["", "", ""]),
];

const SCRIPT_FUNCTIONS: [(&str, [&str; 3]); 1] = [(
    "script callback",
    [
        "function work() { let x = 0; host.each(i => { x += i; }, 10000); return x; }",
        "def work():\n    x = 0\n    def f(i):\n        nonlocal x\n        x += i\n    host.each(f, 10000)\n    return x\n",
        "local x = 0 host.each(function(i) x += i end, 10000) return x",
    ],
)];

fn source(name: &str, body: &str, language: usize) -> String {
    if let Some((_, sources)) = SCRIPT_FUNCTIONS.iter().find(|(n, _)| *n == name) {
        return sources[language].to_owned();
    }
    match language {
        0 => format!(
            "function work() {{ let x = 0, s; const text = 'some text', items = [1, 2, 3, 4], c = new host.Counter(); \
             for (let i = 0; i < {CALLS}; i++) {{ {body}; }} return x; }}"
        ),
        1 => format!(
            "def work():\n    x = 0\n    text = 'some text'\n    items = [1, 2, 3, 4]\n    c = host.Counter()\n    \
             for i in range({CALLS}):\n        {body}\n    return x\n"
        ),
        _ => format!(
            "local x, s = 0, nil local text, items, c = 'some text', {{1, 2, 3, 4}}, host.Counter.new() \
             for i = 1, {CALLS} do {body} end return x"
        ),
    }
}

fn js(engine: &mut Engine, script: &str) {
    match engine.eval(script, false).expect("the script parses") {
        Completion::Value(_) => {}
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

fn bench() {
    let filter = std::env::args().skip(1).find(|a| !a.starts_with('-')).unwrap_or_default();
    let mut b = Bench::new();
    for (name, bodies) in LOOPS {
        let row = |language: &str| format!("{language}: {name}");
        if row("js").contains(&filter) {
            let mut engine = Engine::new();
            assert!(engine.define_module::<host::Module>().is_ok());
            js(&mut engine, &source(name, bodies[0], 0));
            b.run_many(&row("js"), CALLS, || js(&mut engine, "work()"));
        }
        if row("python").contains(&filter) {
            let mut it = Interp::new();
            assert!(lumen_py::bind::module_object::<host::Module>(&mut it).is_ok());
            assert_eq!(it.run_source(&format!("import host\n{}", source(name, bodies[1], 1)), "<bench>"), 0);
            let Ok(main) = it.import_module("__main__") else { panic!("no __main__") };
            let names = it.module_dict(&main);
            let work = lumen_py::vm::dict_get_str(&names, "work").expect("work() is defined");
            b.run_many(&row("python"), CALLS, || assert!(it.call(&work, vec![], vec![]).is_ok()));
        }
        if row("luau").contains(&filter) {
            let mut rt = Runtime::new();
            lumen_luau::bind::install_module::<host::Module>(&mut rt, Some("host")).unwrap();
            let chunk = rt.load(source(name, bodies[2], 2).as_bytes(), "=bench").unwrap_or_else(|e| panic!("{}", e.message()));
            b.run_many(&row("luau"), CALLS, || {
                rt.run_main(chunk.clone(), &[]).unwrap_or_else(|e| panic!("{}", e.message()));
            });
        }
    }
    b.report();
}

fn main() {
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(bench)
        .expect("spawn")
        .join()
        .expect("the benchmark runs");
}
