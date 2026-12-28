//! Stopping a running script from another thread: once the runtime's interrupt handle is raised,
//! every call on the stack ends with the interrupt error within a short time, in loops and in
//! loopless recursion alike, although each GDScript function catches its own run-time errors.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use lumen_common::limits::InterruptHandle;
use lumen_gdscript::runtime::{is_interrupt, INTERRUPTED};
use lumen_gdscript::{Runtime, Value};

const STOP_WITHIN: Duration = Duration::from_millis(1000);

const SCRIPT: &str = "\
func spin():
\tvar i = 0
\twhile true:
\t\ti += 1

func fib(n):
\tif n < 2:
\t\treturn n
\treturn fib(n - 1) + fib(n - 2)

func spin_calls():
\tvar total = 0
\twhile true:
\t\ttotal += fib(12)

func spin_native():
\twhile true:
\t\tvar r = leaf_ping(1)

func spin_native_dropped():
\twhile true:
\t\tleaf_ping(1)
";

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    #[op]
    pub fn leaf_ping(n: i64) -> i64 {
        n
    }
}

fn instance(rt: &mut Runtime) -> Value {
    rt.loader = Some(Box::new(|p| (p == "interrupt.gd").then(|| SCRIPT.to_string())));
    lumen_gdscript::bind::enter(rt);
    lumen_gdscript::bind::install_globals::<leaf::Module>(rt);
    let class = lumen_gdscript::compile::load_script(rt, "interrupt.gd").unwrap_or_else(|e| panic!("{e}"));
    let Value::Class(g) = &class else { panic!("not a class") };
    lumen_gdscript::lang::instantiate(rt, g, &[]).expect("instantiate")
}

/// Calls `method(arg)` on its own thread, interrupts it once it has run for a while, and
/// returns the text of the interrupt error the call ended with (`None`: it ended otherwise) and
/// how long it took to stop once interrupted.
fn interrupted_call(method: &'static str, arg: Option<i64>) -> (Option<String>, Duration) {
    let (tx, rx) = mpsc::channel::<InterruptHandle>();
    let worker = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut rt = Runtime::new();
            rt.output = Box::new(|_| {});
            rt.err_output = Box::new(|_| {});
            let obj = instance(&mut rt);
            let handle = InterruptHandle::new();
            rt.set_interrupt(handle.clone());
            tx.send(handle).unwrap();
            let args: Vec<Value> = arg.map(Value::Int).into_iter().collect();
            match rt.call_method(&obj, method, &args) {
                Err(e) if is_interrupt(&e) => Some(e.as_text().unwrap_or_default().to_string()),
                _ => None,
            }
        })
        .unwrap();
    let handle = rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let sent = Instant::now();
    handle.interrupt();
    let r = worker.join().unwrap();
    (r, sent.elapsed())
}

fn assert_stops(method: &'static str, arg: Option<i64>) {
    let (r, took) = interrupted_call(method, arg);
    assert!(took < STOP_WITHIN, "took {took:?} to stop {method}");
    assert_eq!(r.as_deref(), Some(INTERRUPTED), "{method}");
}

#[test]
fn stops_an_infinite_loop() {
    assert_stops("spin", None);
}

#[test]
fn stops_recursion_without_loops() {
    assert_stops("fib", Some(60));
}

/// The interrupt mostly lands in a callee, whose function-wide catch would return null to the
/// calling loop: it must leave the loop's frame too.
#[test]
fn stops_a_loop_of_calls() {
    assert_stops("spin_calls", None);
}

#[test]
fn stops_a_loop_of_leaf_natives() {
    assert_stops("spin_native", None);
    assert_stops("spin_native_dropped", None);
}

#[test]
fn a_handle_that_is_not_raised_changes_nothing() {
    let r = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            let mut rt = Runtime::new();
            let obj = instance(&mut rt);
            rt.set_interrupt(InterruptHandle::new());
            rt.call_method(&obj, "fib", &[Value::Int(20)]).ok().and_then(|v| v.as_int())
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(r, Some(6765));
}
