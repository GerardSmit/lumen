//! Tick budgets in GDScript: counting, failing scripts and waiting for more.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use lumen_common::limits::{InterruptHandle, TickBudget, WhenSpent};
use lumen_gdscript::runtime::is_interrupt;
use lumen_gdscript::{Runtime, Value};

const SCRIPT: &str = "\
func for_loop(n):
\tfor i in range(n):
\t\tpass
\treturn n

func while_loop(n):
\tvar i = 0
\twhile i < n:
\t\ti += 1
\treturn i

func nested(n, m):
\tfor i in range(n):
\t\tfor j in range(m):
\t\t\tpass

func fib(n):
\tif n < 2:
\t\treturn n
\treturn fib(n - 1) + fib(n - 2)

func finds(n):
\tvar a = range(n)
\twhile true:
\t\ta.find(-1)

func adds(n):
\tvar a = range(n)
\twhile true:
\t\tvar b = a + a

func add(a, b):
\treturn a + b

func calls(n):
\tvar s = 0
\tfor i in range(n):
\t\ts = add(s, 1)
\treturn s

func catches(n):
\tvar r = while_loop(n)
\tprint(\"after \", r == null)
\treturn 7

func goes_on():
\twhile_loop(10000000)
\tvar i = 0
\twhile i < 10000000:
\t\ti += 1
\tprint(\"not reached\")
\treturn i
";

type Text = Rc<RefCell<String>>;

struct Gd {
    rt: Runtime,
    obj: Value,
    budget: TickBudget,
    out: Text,
    err: Text,
}

fn sink(text: &Text) -> Box<dyn FnMut(&str)> {
    let text = text.clone();
    Box::new(move |line| {
        let mut t = text.borrow_mut();
        t.push_str(line);
        t.push('\n');
    })
}

impl Gd {
    fn new(ticks: u64, when: WhenSpent) -> Gd {
        let (out, err) = (Text::default(), Text::default());
        let mut rt = Runtime::new();
        rt.output = sink(&out);
        rt.err_output = sink(&err);
        let budget = TickBudget::new(ticks, when);
        budget.count_time(false);
        rt.set_tick_budget(Some(budget.clone()));
        rt.loader = Some(Box::new(|p| (p == "ticks.gd").then(|| SCRIPT.to_string())));
        lumen_gdscript::bind::enter(&mut rt);
        let class = lumen_gdscript::compile::load_script(&mut rt, "ticks.gd").unwrap_or_else(|e| panic!("{e}"));
        let Value::Class(g) = &class else { panic!("not a class") };
        let obj = lumen_gdscript::lang::instantiate(&mut rt, g, &[]).expect("instantiate");
        Gd { rt, obj, budget, out, err }
    }

    fn call(&mut self, method: &str, args: &[i64]) -> Value {
        let args: Vec<Value> = args.iter().map(|&n| Value::Int(n)).collect();
        self.rt.call_method(&self.obj, method, &args).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    fn int(&mut self, method: &str, args: &[i64]) -> Option<i64> {
        self.call(method, args).as_int()
    }

    /// Turns of 10 000 ticks until the script has some after its debt.
    fn refill(&self) {
        while self.budget.is_spent() {
            self.budget.refill(10_000);
        }
    }

    fn errors(&mut self) -> String {
        std::mem::take(&mut *self.err.borrow_mut())
    }

    fn out_of_ticks(&mut self, method: &str, args: &[i64]) {
        let r = self.call(method, args);
        assert!(matches!(r, Value::Nil), "{method}: {r:?}");
        let err = self.errors();
        assert!(err.contains("out of ticks"), "{method}: {err}");
    }
}

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    let t = std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap();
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
        let cases: [(&str, &[i64], u64); 6] = [
            ("for_loop", &[1_000_000], 1_000_000),
            ("while_loop", &[1_000_000], 1_000_000),
            ("nested", &[1000, 1000], 1_000_000),
            ("nested", &[100_000, 10], 1_100_000),
            ("fib", &[25], 242_785),
            ("calls", &[500_000], 1_000_000),
        ];
        for (method, args, want) in cases {
            let mut gd = Gd::new(u64::MAX, WhenSpent::Fail);
            let before = gd.budget.used();
            gd.call(method, args);
            assert_eq!(gd.errors(), "");
            within(gd.budget.used() - before, want, method);
        }
    });
}

#[test]
fn fails_when_spent_and_runs_again_after_a_refill() {
    on_big_stack(|| {
        for when in [WhenSpent::Fail, WhenSpent::Pause] {
            let mut gd = Gd::new(10_000, when);
            gd.out_of_ticks("while_loop", &[10_000_000]);
            within(gd.budget.used(), 10_000, "while_loop");
            for (method, n) in [("for_loop", 10_000_000), ("fib", 32), ("calls", 10_000_000)] {
                gd.refill();
                gd.out_of_ticks(method, &[n]);
            }
            gd.refill();
            assert_eq!(gd.int("while_loop", &[1000]), Some(1000));
            assert_eq!(gd.errors(), "");
        }
    });
}

#[test]
fn the_caller_of_a_function_that_ran_out_goes_on() {
    on_big_stack(|| {
        let mut gd = Gd::new(10_000, WhenSpent::Fail);
        assert_eq!(gd.int("catches", &[10_000_000]), Some(7));
        assert_eq!(*gd.out.borrow(), "after true\n");
        let err = gd.errors();
        assert!(err.contains("out of ticks"), "{err}");
    });
}

#[test]
fn a_caller_fails_at_its_next_poll_while_the_budget_is_spent() {
    on_big_stack(|| {
        let mut gd = Gd::new(10_000, WhenSpent::Fail);
        gd.out_of_ticks("goes_on", &[]);
        assert_eq!(*gd.out.borrow(), "");
        assert!(gd.budget.used() < 20_000, "{}", gd.budget.used());
    });
}

#[test]
fn the_host_fails_a_script_once() {
    on_big_stack(|| {
        let mut gd = Gd::new(u64::MAX, WhenSpent::Pause);
        gd.budget.fail("Too long without yielding");
        assert_eq!(gd.int("catches", &[1_000_000]), Some(7));
        assert_eq!(*gd.out.borrow(), "after true\n");
        let err = gd.errors();
        assert!(err.contains("Too long without yielding"), "{err}");
        assert_eq!(gd.int("while_loop", &[1_000_000]), Some(1_000_000));
        assert_eq!(gd.errors(), "");
    });
}

#[test]
fn waits_for_another_thread() {
    on_big_stack(|| {
        let mut gd = Gd::new(1_000, WhenSpent::Wait);
        let host = gd.budget.clone();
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
        assert_eq!(gd.int("while_loop", &[200_000]), Some(200_000));
        drop(done);
        let refills = refill.join().unwrap();
        assert!(refills > 5, "{refills} refills");
    });
}

#[test]
fn an_interrupt_stops_a_waiting_script() {
    on_big_stack(|| {
        let mut gd = Gd::new(1_000, WhenSpent::Wait);
        let handle = InterruptHandle::new();
        gd.rt.set_interrupt(handle.clone());
        let (done, waiting) = mpsc::channel::<()>();
        let host = gd.budget.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            handle.interrupt();
            // Lets a script that the interrupt does not stop go on.
            if waiting.recv_timeout(Duration::from_secs(5)) == Err(mpsc::RecvTimeoutError::Timeout) {
                host.refill(u64::MAX);
            }
        });
        let r = gd.rt.call_method(&gd.obj, "while_loop", &[Value::Int(10_000_000)]);
        drop(done);
        stopper.join().unwrap();
        let e = r.expect_err("the call ends with the interrupt");
        assert!(is_interrupt(&e), "{e:?}");
        assert!(gd.budget.used() < 100_000, "{}", gd.budget.used());
    });
}

/// Natives and operators that take long are charged for their time, so that a loop around them ends soon.
#[test]
fn natives_that_take_long_cost_ticks() {
    on_big_stack(|| {
        for method in ["finds", "adds"] {
            let mut gd = Gd::new(20_000, WhenSpent::Fail);
            gd.budget.count_time(true);
            gd.out_of_ticks(method, &[100_000]);
            // One turn may take that long in a build without optimizations.
            let (used, most) = (gd.budget.used(), if cfg!(debug_assertions) { 8_000_000 } else { 400_000 });
            assert!(used < most, "{method}: {used}");
        }
    });
}
