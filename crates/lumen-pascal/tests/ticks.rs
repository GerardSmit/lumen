//! Tick budgets in Pascal: counting, failing scripts and waiting for more.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use lumen_common::limits::{InterruptHandle, TickBudget, WhenSpent};
use lumen_pascal::runtime::Program;
use lumen_pascal::{Options, Runtime, Value};

const SCRIPT: &str = "program Ticks;

procedure ForLoop(N: Integer);
var
  I: Integer;
begin
  for I := 1 to N do
  begin
  end;
end;

function WhileLoop(N: Integer): Integer;
var
  I: Integer;
begin
  I := 0;
  while I < N do
    I := I + 1;
  Result := I;
end;

procedure Nested(N, M: Integer);
var
  I, J: Integer;
begin
  for I := 1 to N do
    for J := 1 to M do
    begin
    end;
end;

function Fib(N: Integer): Integer;
begin
  if N < 2 then
    Result := N
  else
    Result := Fib(N - 1) + Fib(N - 2);
end;

procedure Finds(N: Integer);
var
  S: string;
begin
  S := 'ab';
  while Length(S) < N do
    S := S + S;
  while True do
    Pos('bb', S);
end;

function Add(A, B: Integer): Integer;
begin
  Result := A + B;
end;

procedure Calls(N: Integer);
var
  I, S: Integer;
begin
  S := 0;
  for I := 1 to N do
    S := Add(S, 1);
end;

procedure Catches(N: Integer);
begin
  try
    WhileLoop(N);
    WriteLn('ran');
  except
    WriteLn(ExceptionParam);
  end;
end;

begin
end.
";

type Lines = Rc<RefCell<Vec<String>>>;

struct Pas {
    rt: Runtime,
    program: Program,
    budget: TickBudget,
    lines: Lines,
}

impl Pas {
    fn new(ticks: u64, when: WhenSpent) -> Pas {
        let lines = Lines::default();
        let sink = lines.clone();
        let mut rt = Runtime::with_options(Options {
            output: Box::new(move |line| sink.borrow_mut().push(line.to_string())),
            ..Options::default()
        });
        let budget = TickBudget::new(ticks, when);
        budget.count_time(false);
        rt.set_tick_budget(Some(budget.clone()));
        let program = rt.load("ticks", SCRIPT).unwrap();
        rt.run_main(&program).unwrap();
        Pas { rt, program, budget, lines }
    }

    fn call(&mut self, name: &str, args: &[i64]) -> Result<Value, String> {
        let args: Vec<Value> = args.iter().map(|&n| Value::Int(n)).collect();
        match self.rt.call(&self.program, name, &args) {
            Ok(o) => Ok(o.ret),
            Err(e) => Err(self.rt.error_text(&e)),
        }
    }

    fn out_of_ticks(&mut self, name: &str, args: &[i64]) {
        let e = self.call(name, args).expect_err("the call fails");
        assert!(e.contains("out of ticks"), "{name}: {e}");
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.borrow_mut())
    }
}

fn within(got: u64, want: u64, what: &str) {
    assert!(got >= want * 9 / 10 && got <= want * 11 / 10 + 2048, "{what}: {got} ticks, not about {want}");
}

#[test]
fn counts_turns_and_calls() {
    let cases: [(&str, &[i64], u64); 6] = [
        ("ForLoop", &[1_000_000], 1_000_000),
        ("WhileLoop", &[1_000_000], 1_000_000),
        ("Nested", &[1000, 1000], 1_000_000),
        ("Nested", &[100_000, 10], 1_100_000),
        ("Fib", &[25], 242_785),
        ("Calls", &[500_000], 1_000_000),
    ];
    for (name, args, want) in cases {
        let mut pas = Pas::new(u64::MAX, WhenSpent::Fail);
        let before = pas.budget.used();
        pas.call(name, args).unwrap();
        within(pas.budget.used() - before, want, name);
    }
}

#[test]
fn fails_when_spent_and_runs_again_after_a_refill() {
    for when in [WhenSpent::Fail, WhenSpent::Pause] {
        let mut pas = Pas::new(10_000, when);
        pas.out_of_ticks("WhileLoop", &[10_000_000]);
        within(pas.budget.used(), 10_000, "WhileLoop");
        for (name, n) in [("ForLoop", 10_000_000), ("Fib", 32), ("Calls", 10_000_000)] {
            pas.budget.refill(10_000);
            pas.out_of_ticks(name, &[n]);
        }
        pas.budget.refill(100_000);
        assert!(matches!(pas.call("WhileLoop", &[1000]), Ok(Value::Int(1000))), "{when:?}");
    }
}

#[test]
fn a_script_can_catch_running_out() {
    let mut pas = Pas::new(10_000, WhenSpent::Fail);
    pas.call("Catches", &[10_000_000]).unwrap();
    let lines = pas.take();
    assert!(matches!(&lines[..], [l] if l.contains("out of ticks")), "{lines:?}");
}

#[test]
fn the_host_fails_a_script_once() {
    let mut pas = Pas::new(u64::MAX, WhenSpent::Pause);
    pas.budget.fail("Too long without yielding");
    pas.call("Catches", &[1_000_000]).unwrap();
    assert_eq!(pas.take(), ["Too long without yielding"]);
    pas.call("Catches", &[1_000_000]).unwrap();
    assert_eq!(pas.take(), ["ran"]);
}

#[test]
fn waits_for_another_thread() {
    let mut pas = Pas::new(1_000, WhenSpent::Wait);
    let host = pas.budget.clone();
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
    assert!(matches!(pas.call("WhileLoop", &[200_000]), Ok(Value::Int(200_000))));
    drop(done);
    let refills = refill.join().unwrap();
    assert!(refills > 5, "{refills} refills");
}

#[test]
fn an_interrupt_stops_a_waiting_script() {
    let mut pas = Pas::new(1_000, WhenSpent::Wait);
    let handle = InterruptHandle::new();
    pas.rt.set_interrupt(handle.clone());
    let (done, waiting) = mpsc::channel::<()>();
    let host = pas.budget.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        handle.interrupt();
        // Lets a script that the interrupt does not stop go on.
        if waiting.recv_timeout(Duration::from_secs(5)) == Err(mpsc::RecvTimeoutError::Timeout) {
            host.refill(u64::MAX);
        }
    });
    let r = pas.call("WhileLoop", &[10_000_000]);
    drop(done);
    stopper.join().unwrap();
    let e = r.expect_err("the call ends with the interrupt");
    assert!(pas.rt.interrupted());
    assert!(e.contains("interrupted"), "{e}");
    assert!(pas.budget.used() < 100_000, "{}", pas.budget.used());
}

/// Natives that take long are charged for their time, so that a loop around them ends soon.
#[test]
fn natives_that_take_long_cost_ticks() {
    let mut pas = Pas::new(20_000, WhenSpent::Fail);
    pas.budget.count_time(true);
    pas.out_of_ticks("Finds", &[1_000_000]);
    assert!(pas.budget.used() < 400_000, "{}", pas.budget.used());
}
