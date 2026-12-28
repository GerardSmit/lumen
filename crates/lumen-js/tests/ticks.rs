//! Tick budgets in JavaScript: counting, failing scripts and waiting for more.

#[path = "support/mode.rs"]
mod mode;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_js::bytecode::Tier;
use lumen_js::{Completion, Engine};
use mode::Mode;

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    let t = std::thread::Builder::new().stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE).spawn(f).unwrap();
    if let Err(e) = t.join() {
        std::panic::resume_unwind(e);
    }
}

fn modes() -> Vec<Mode> {
    vec![
        Mode::Bytecode,
        #[cfg(feature = "jit")]
        Mode::Hot,
        #[cfg(feature = "jit")]
        Mode::Eager,
    ]
}

fn budgeted(mode: Mode, ticks: u64, when: WhenSpent) -> (Engine, TickBudget) {
    let mut engine = mode.engine(0);
    let budget = TickBudget::new(ticks, when);
    engine.set_tick_budget(Some(budget.clone()));
    (engine, budget)
}

fn value(engine: &mut Engine, src: &str) -> String {
    match engine.eval(src, false).expect("parse") {
        Completion::Value(v) => v,
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

fn out_of_ticks(engine: &mut Engine, src: &str) {
    match engine.eval(src, false).expect("parse") {
        Completion::Throw { name, message } => {
            assert_eq!(name, "Error");
            assert!(message.contains("out of ticks"), "{message}");
        }
        Completion::Value(v) => panic!("ran to {v}"),
    }
}

fn within(got: u64, want: u64, what: &str) {
    assert!(got >= want * 9 / 10 && got <= want * 11 / 10 + 2048, "{what}: {got} ticks, not about {want}");
}

/// Ticks of a method that makes `calls` calls. The turns of its own loop may count next to them.
fn with_turns(got: u64, calls: u64, what: &str) {
    assert!(got >= calls * 9 / 10 && got <= calls * 22 / 10, "{what}: {got} ticks for {calls} calls");
}

/// Ticks that `src` takes after `setup`, and what it gives.
fn counted(mode: Mode, setup: &str, src: &str) -> (u64, String) {
    let (mut engine, budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
    value(&mut engine, setup);
    let before = budget.used();
    let v = value(&mut engine, src);
    (budget.used() - before, v)
}

const SPIN: &str = "function spin(n) { let i = 0; while (i < n) i++; return i; }";

#[test]
fn counts_turns_and_calls() {
    on_big_stack(|| {
        let cases = [
            ("function f() { for (let i = 0; i < 1000000; i++) {} }", 1_000_000),
            ("function f() { let n = 0; while (n < 1000000) n++; }", 1_000_000),
            ("function f() { for (let i = 0; i < 1000; i++) for (let j = 0; j < 1000; j++) {} }", 1_000_000),
            ("function f() { for (let i = 0; i < 100000; i++) for (let j = 0; j < 10; j++) {} }", 1_100_000),
            ("function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } function f() { fib(25); }", 242_785),
        ];
        for mode in modes() {
            for (setup, want) in cases {
                let (used, _) = counted(mode, setup, "f()");
                within(used, want, &format!("{mode:?} {setup}"));
            }
        }
    });
}

/// Also those between interpreted code and compiled code, of which there are many while it is compiled.
#[test]
fn counts_every_call_once() {
    on_big_stack(|| {
        let setup = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } function f() { fib(25); }";
        for mode in modes() {
            for _ in 0..5 {
                let (used, _) = counted(mode, setup, "f()");
                assert!((242_700..=242_900).contains(&used), "{mode:?}: {used} ticks");
            }
        }
    });
}

#[test]
fn counts_calls_of_a_small_function_from_a_loop() {
    on_big_stack(|| {
        let setup = "function add(a, b) { return a + b; }
            function f() { let s = 0; for (let i = 0; i < 500000; i++) s = add(s, 1); return s; }";
        for mode in modes() {
            let (used, v) = counted(mode, setup, "f()");
            assert_eq!(v, "500000", "{mode:?}");
            within(used, 1_000_000, &format!("{mode:?}"));
        }
    });
}

#[test]
fn counts_generators() {
    on_big_stack(|| {
        let setup = "function* up(n) { for (let i = 0; i < n; i++) yield i; }
            function f() { let s = 0; for (const x of up(200000)) s += x; return s; }";
        for mode in modes() {
            let (used, v) = counted(mode, setup, "f()");
            assert_eq!(v, "19999900000", "{mode:?}");
            // Whether resuming a generator counts as a call is left open.
            assert!((360_000..=662_048).contains(&used), "{mode:?}: {used} ticks");
        }
    });
}

#[test]
fn counts_callbacks_of_natives() {
    on_big_stack(|| {
        let setup = "var a = []; for (let i = 0; i < 100000; i++) a.push((i * 7919) % 100003);";
        for mode in modes() {
            let map = "function f() { for (let i = 0; i < 5; i++) a.map(x => x + 1); } f()";
            let (used, _) = counted(mode, setup, map);
            with_turns(used, 500_000, &format!("{mode:?} map"));

            let sort = "function f() { let n = 0; a.slice().sort((x, y) => { n++; return x - y; }); return n; } f()";
            let (used, calls) = counted(mode, setup, sort);
            with_turns(used, calls.parse().unwrap(), &format!("{mode:?} sort"));
        }
    });
}

#[test]
fn a_loop_outside_of_functions_is_counted() {
    on_big_stack(|| {
        for mode in modes() {
            let (mut engine, _) = budgeted(mode, 10_000, WhenSpent::Fail);
            out_of_ticks(&mut engine, "for (let i = 0; i < 2000000; i++) {}");
        }
    });
}

#[test]
fn the_tree_walker_counts() {
    on_big_stack(|| {
        let mut engine = Engine::new();
        engine.set_tier(Tier::Interp);
        let budget = TickBudget::new(200_000, WhenSpent::Fail);
        engine.set_tick_budget(Some(budget.clone()));
        value(&mut engine, SPIN);
        assert_eq!(value(&mut engine, "spin(100000)"), "100000");
        within(budget.used(), 100_000, "a loop");
        let before = budget.used();
        value(&mut engine, "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(18)");
        within(budget.used() - before, 8_361, "calls");
        out_of_ticks(&mut engine, "for (;;) {}");
        out_of_ticks(&mut engine, "function forever() { forever.n++; return forever(); } while (true) try { forever(); } catch (e) { if (e.name !== 'RangeError') throw e; }");
    });
}

#[test]
fn a_loop_in_a_constructor_is_counted() {
    on_big_stack(|| {
        for mode in modes() {
            let (mut engine, _) = budgeted(mode, 10_000, WhenSpent::Fail);
            out_of_ticks(&mut engine, "class Base { constructor() { for (;;) {} } } new Base()");
            let (mut engine, _) = budgeted(mode, 10_000, WhenSpent::Fail);
            out_of_ticks(&mut engine, "class Base {} class Derived extends Base { constructor() { super(); for (;;) {} } } new Derived()");
            let (mut engine, _) = budgeted(mode, 10_000, WhenSpent::Fail);
            out_of_ticks(&mut engine, "with ({}) { for (;;) {} }");
        }
    });
}

#[test]
fn fails_when_spent_and_runs_again_after_a_refill() {
    on_big_stack(|| {
        for mode in modes() {
            for when in [WhenSpent::Fail, WhenSpent::Pause] {
                let (mut engine, budget) = budgeted(mode, 10_000, when);
                value(&mut engine, SPIN);
                out_of_ticks(&mut engine, "spin(10000000)");
                within(budget.used(), 10_000, &format!("{mode:?} {when:?}"));
                budget.refill(100_000);
                assert_eq!(value(&mut engine, "spin(1000)"), "1000", "{mode:?} {when:?}");

                let fib = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(32)";
                budget.refill(10_000);
                out_of_ticks(&mut engine, fib);
            }
        }
    });
}

#[test]
fn a_script_can_catch_running_out() {
    on_big_stack(|| {
        for mode in modes() {
            let (mut engine, _) = budgeted(mode, 10_000, WhenSpent::Fail);
            let src = "function f() { try { for (let i = 0; i < 10000000; i++) {} return 'ran'; }
                catch (e) { return e.name + ': ' + e.message; } } f()";
            let caught = value(&mut engine, src);
            assert!(caught.starts_with("Error: ") && caught.contains("out of ticks"), "{mode:?}: {caught}");
        }
    });
}

#[test]
fn the_host_fails_a_script_once() {
    on_big_stack(|| {
        for mode in modes() {
            let (mut engine, budget) = budgeted(mode, u64::MAX, WhenSpent::Pause);
            value(&mut engine, "function f() { try { for (let i = 0; i < 1000000; i++) {} return 'ran'; } catch (e) { return e.message; } }");
            budget.fail("Too long without yielding");
            assert_eq!(value(&mut engine, "f()"), "Too long without yielding", "{mode:?}");
            assert_eq!(value(&mut engine, "f()"), "ran", "{mode:?}");
        }
    });
}

/// Lets a script that still waits after a few seconds go on, until the sender is dropped.
fn watchdog(budget: &TickBudget) -> mpsc::Sender<()> {
    let (done, waiting) = mpsc::channel();
    let budget = budget.clone();
    std::thread::spawn(move || {
        if waiting.recv_timeout(Duration::from_secs(5)) == Err(mpsc::RecvTimeoutError::Timeout) {
            budget.refill(u64::MAX);
        }
    });
    done
}

#[test]
fn waits_for_another_thread() {
    on_big_stack(|| {
        for mode in modes() {
            let (mut engine, budget) = budgeted(mode, 1_000, WhenSpent::Wait);
            value(&mut engine, SPIN);
            let host = budget.clone();
            let (done, waiting) = mpsc::channel::<()>();
            let refill = std::thread::spawn(move || {
                let mut refills = 0;
                while waiting.recv_timeout(Duration::from_millis(1)) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if host.is_spent() {
                        host.refill(10_000);
                        refills += 1;
                    }
                }
                refills
            });
            assert_eq!(value(&mut engine, "spin(200000)"), "200000", "{mode:?}");
            drop(done);
            let refills = refill.join().unwrap();
            assert!(refills > 5, "{mode:?}: {refills} refills");
        }
    });
}

#[test]
fn an_interrupt_stops_a_waiting_script() {
    on_big_stack(|| {
        for mode in modes() {
            let (mut engine, budget) = budgeted(mode, 1_000, WhenSpent::Wait);
            let stop = Arc::new(AtomicBool::new(false));
            engine.set_interrupt(stop.clone());
            value(&mut engine, SPIN);
            let done = watchdog(&budget);
            let interrupt = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::SeqCst);
            });
            let _ = engine.eval("spin(10000000)", false);
            drop(done);
            interrupt.join().unwrap();
            assert!(engine.is_terminated(), "{mode:?}");
            assert!(budget.used() < 100_000, "{mode:?}: the watchdog let it go on");
        }
    });
}
