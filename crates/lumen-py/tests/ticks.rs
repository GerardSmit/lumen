//! Tick budgets in Python: counting, failing scripts and waiting for more.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_py::{Interp, Output};

#[derive(Default)]
struct Captured {
    out: Vec<u8>,
    err: Vec<u8>,
}

struct Capture(Rc<RefCell<Captured>>);

impl Output for Capture {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().out.extend_from_slice(bytes);
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().err.extend_from_slice(bytes);
    }
}

struct Py {
    it: Interp,
    budget: TickBudget,
    captured: Rc<RefCell<Captured>>,
}

impl Py {
    fn new(ticks: u64, when: WhenSpent) -> Py {
        let captured = Rc::new(RefCell::new(Captured::default()));
        let mut it = Interp::new();
        it.set_output(Box::new(Capture(captured.clone())));
        let budget = TickBudget::new(ticks, when);
        it.set_tick_budget(Some(budget.clone()));
        Py { it, budget, captured }
    }

    /// The exit status and what was written to stdout and stderr.
    fn run(&mut self, src: &str) -> (i32, String, String) {
        let code = self.it.run_source(src, "<ticks>");
        self.it.flush_out();
        let c = std::mem::take(&mut *self.captured.borrow_mut());
        (code, String::from_utf8_lossy(&c.out).into_owned(), String::from_utf8_lossy(&c.err).into_owned())
    }

    fn ok(&mut self, src: &str) -> String {
        let (code, out, err) = self.run(src);
        assert_eq!(code, 0, "{err}");
        out
    }

    fn out_of_ticks(&mut self, src: &str) {
        let (code, _, err) = self.run(src);
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("RuntimeError") && err.contains("out of ticks"), "{err}");
    }
}

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    let t = std::thread::Builder::new().stack_size(1 << 26).spawn(f).unwrap();
    if let Err(e) = t.join() {
        std::panic::resume_unwind(e);
    }
}

fn within(got: u64, want: u64, what: &str) {
    assert!(got >= want * 9 / 10 && got <= want * 11 / 10 + 2048, "{what}: {got} ticks, not about {want}");
}

#[test]
fn counts_turns_and_calls() {
    on_big_stack(|| {
        let cases = [
            ("for i in range(1000000):\n    pass\n", 1_000_000),
            ("n = 0\nwhile n < 1000000:\n    n += 1\n", 1_000_000),
            ("def f():\n    for i in range(1000):\n        for j in range(1000):\n            pass\nf()\n", 1_000_000),
            ("for i in range(100000):\n    for j in range(10):\n        pass\n", 1_100_000),
            ("def fib(n):\n    return n if n < 2 else fib(n - 1) + fib(n - 2)\nfib(25)\n", 242_785),
            ("def add(a, b):\n    return a + b\ndef f():\n    s = 0\n    for i in range(500000):\n        s = add(s, 1)\nf()\n", 1_000_000),
            ("x = [i for i in range(500000)]\n", 500_000),
        ];
        for (src, want) in cases {
            let mut py = Py::new(u64::MAX, WhenSpent::Fail);
            py.ok(src);
            within(py.budget.used(), want, src);
        }
    });
}

#[test]
fn counts_generators() {
    on_big_stack(|| {
        let cases = [
            "def up(n):\n    for i in range(n):\n        yield i\ns = 0\nfor x in up(200000):\n    s += x\nprint(s)\n",
            "print(sum(i for i in range(200000)))\n",
        ];
        for (src, least) in cases.into_iter().zip([400_000, 200_000]) {
            let mut py = Py::new(u64::MAX, WhenSpent::Fail);
            assert_eq!(py.ok(src), "19999900000\n");
            // Whether resuming a generator counts as a call is left open.
            let used = py.budget.used();
            assert!(used >= least * 9 / 10 && used <= (least + 200_000) * 11 / 10 + 2048, "{src}: {used} ticks");
        }
    });
}

#[test]
fn fails_when_spent_and_runs_again_after_a_refill() {
    on_big_stack(|| {
        let scripts = [
            "for i in range(10000000):\n    pass\n",
            "def fib(n):\n    return n if n < 2 else fib(n - 1) + fib(n - 2)\nfib(32)\n",
            "def up():\n    for i in range(10000000):\n        yield i\nfor x in up():\n    pass\n",
            "x = [i for i in range(10000000)]\n",
            "x = sum(i for i in range(10000000))\n",
        ];
        for when in [WhenSpent::Fail, WhenSpent::Pause] {
            let mut py = Py::new(10_000, when);
            for (src, given) in scripts.into_iter().zip((10_000..).step_by(10_000)) {
                py.budget.refill(10_000);
                py.out_of_ticks(src);
                // What one overdrew comes off the turn of the next.
                within(py.budget.used(), given, src);
            }
            py.budget.refill(100_000);
            assert_eq!(py.ok("print(sum(i for i in range(10)))\n"), "45\n");
        }
    });
}

#[test]
fn a_script_can_catch_running_out() {
    on_big_stack(|| {
        let mut py = Py::new(10_000, WhenSpent::Fail);
        let out = py.ok("try:\n    for i in range(10000000):\n        pass\nexcept RuntimeError as e:\n    print('caught', e)\n");
        assert!(out.starts_with("caught ") && out.contains("out of ticks"), "{out}");
    });
}

#[test]
fn the_host_fails_a_script_once() {
    on_big_stack(|| {
        let mut py = Py::new(u64::MAX, WhenSpent::Pause);
        let src = "try:\n    for i in range(1000000):\n        pass\n    print('ran')\nexcept RuntimeError as e:\n    print(e)\n";
        py.budget.fail("Too long without yielding");
        assert_eq!(py.ok(src), "Too long without yielding\n");
        assert_eq!(py.ok(src), "ran\n");
    });
}

const COUNT: &str = "n = 0\nwhile n < 200000:\n    n += 1\nprint(n)\n";

#[test]
fn waits_for_another_thread() {
    on_big_stack(|| {
        let mut py = Py::new(1_000, WhenSpent::Wait);
        let host = py.budget.clone();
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
        assert_eq!(py.ok(COUNT), "200000\n");
        drop(done);
        let refills = refill.join().unwrap();
        assert!(refills > 5, "{refills} refills");
    });
}

#[test]
fn an_interrupt_stops_a_waiting_script() {
    on_big_stack(|| {
        let mut py = Py::new(1_000, WhenSpent::Wait);
        let handle = py.it.interrupt_handle();
        let (done, waiting) = mpsc::channel::<()>();
        let host = py.budget.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            handle.interrupt();
            // Lets a script that the interrupt does not stop go on.
            if waiting.recv_timeout(Duration::from_secs(5)) == Err(mpsc::RecvTimeoutError::Timeout) {
                host.refill(u64::MAX);
            }
        });
        let (code, out, err) = py.run(COUNT);
        drop(done);
        stopper.join().unwrap();
        assert_eq!(code, 130, "{out}{err}");
        assert!(py.it.was_interrupted());
        assert!(err.contains("KeyboardInterrupt"), "{err}");
    });
}
