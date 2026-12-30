//! Tick budgets on the toy language, interpreted and as native code: counting, pausing threads and
//! failing them.

mod toy {
    #![allow(dead_code)]
    const TOY_INT: bool = false;
    const TOY_SAFEPOINTS: bool = true;
    #[cfg(feature = "jit")]
    const TOY_FACTS: bool = false;
    include!("support/toy_lang.rs");
}

use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::bytecode::*;
use lumen_vm::exec::Suspend;
use toy::*;

const MODES: [JitMode; 3] = [JitMode::Off, JitMode::Eager, JitMode::On];

fn budgeted(mode: JitMode, ticks: u64, when: WhenSpent) -> (Toy, TickBudget) {
    let budget = TickBudget::new(ticks, when);
    budget.count_time(false);
    let toy = Toy { jit: ToyJit(mode), ticks: Some(budget.clone()), ..Toy::default() };
    (toy, budget)
}

fn within(got: u64, want: u64, what: &str) {
    assert!(got >= want * 9 / 10 && got <= want * 11 / 10 + 2048, "{what}: {got} ticks, not about {want}");
}

/// `function(n) for i = 1, n do for j = 1, n do end end end`
fn nested_loops() -> Value {
    let mut b = Builder::<Toy>::new("nested", 1, false);
    b.abc(Op::Move, 1, 0, 0);
    b.load_int(2, 1).unwrap();
    b.load_int(3, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 1);
    let outer = b.pc();
    b.abc(Op::Move, 4, 0, 0);
    b.load_int(5, 1).unwrap();
    b.load_int(6, 1).unwrap();
    let inner_done = b.jump(Op::ForNPrep, 4);
    let inner = b.pc();
    b.jump_to(Op::ForNLoop, 4, None, inner).unwrap();
    b.here(inner_done).unwrap();
    b.jump_to(Op::ForNLoop, 1, None, outer).unwrap();
    b.here(done).unwrap();
    b.abc(Op::Return, 0, 1, 0);
    func(build(b))
}

/// A thread that runs `f(n)` and may suspend.
fn thread(toy: &mut Toy, f: Value, n: f64) -> Thread<Toy> {
    let mut th = Thread::new();
    th.set_yieldable(true);
    th.prepare(toy, f, &[num(n)]).unwrap();
    th
}

/// Run `th` in turns of `turn` ticks; its result and how many turns it took.
fn in_turns(toy: &mut Toy, th: &mut Thread<Toy>, budget: &TickBudget, turn: u64) -> (Value, usize) {
    for turns in 1..100_000 {
        match run(toy, th, None).unwrap() {
            Exit::Suspend(Suspend::Yield(_)) => {
                assert!(th.paused());
                budget.refill(turn);
            }
            Exit::Return(n) => {
                assert_eq!(n, 1);
                assert!(!th.paused());
                return (th.slot(th.top() - 1).clone(), turns);
            }
            Exit::Suspend(_) => panic!("suspended otherwise"),
        }
    }
    panic!("does not end");
}

fn out_of_ticks(e: Value) {
    assert!(matches!(&e, Value::Str(s) if s.contains("out of ticks")), "{e:?}");
}

#[test]
fn counts_turns_and_calls() {
    for mode in MODES {
        let cases = [("loop", sum_loop(), 1_000_000.0, 1_000_000), ("nested loops", nested_loops(), 1000.0, 1_000_000)];
        for (what, f, n, want) in cases {
            let (mut t, budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
            run_fn(&mut t, f, &[num(n)]).unwrap();
            within(budget.used(), want, &format!("{mode:?} {what}"));
        }

        let (mut t, budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
        let f = fib_closure(&mut t);
        assert_eq!(run_fn(&mut t, f, &[num(25.0)]), Ok(vec![num(75_025.0)]), "{mode:?}");
        within(budget.used(), 242_785, &format!("{mode:?} recursion"));

        let (mut t, budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
        assert_eq!(run_fn(&mut t, closure_loop(), &[num(500_000.0)]), Ok(vec![num(500_000.0)]), "{mode:?}");
        within(budget.used(), 1_000_000, &format!("{mode:?} loop of calls"));
    }
}

#[test]
fn a_thread_pauses_and_goes_on() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, 10_000, WhenSpent::Pause);
        let mut th = thread(&mut t, sum_loop(), 300_000.0);
        let (v, turns) = in_turns(&mut t, &mut th, &budget, 10_000);
        assert_eq!(v, num(45_000_150_000.0), "{mode:?}");
        assert!((20..=40).contains(&turns), "{mode:?}: {turns} turns");
    }
}

#[test]
fn recursion_pauses() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, 5_000, WhenSpent::Pause);
        let f = fib_closure(&mut t);
        let mut th = thread(&mut t, f, 22.0);
        let (v, turns) = in_turns(&mut t, &mut th, &budget, 5_000);
        assert_eq!(v, num(17_711.0), "{mode:?}");
        assert!(turns > 5, "{mode:?}: {turns} turns");
    }
}

#[test]
fn a_thread_that_is_not_pausable_runs_on_and_then_fails() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, 1_000, WhenSpent::Pause);
        let mut th = thread(&mut t, sum_loop(), 50_000.0);
        th.set_pausable(false);
        assert!(matches!(run(&mut t, &mut th, None), Ok(Exit::Return(1))), "{mode:?}");
        within(budget.used(), 50_000, &format!("{mode:?}"));

        let (mut t, budget) = budgeted(mode, 1_000, WhenSpent::Pause);
        budget.set_overdraft(100_000);
        let mut th = thread(&mut t, sum_loop(), 10_000_000.0);
        th.set_pausable(false);
        let Err(e) = run(&mut t, &mut th, None) else { panic!("{mode:?}: did not fail") };
        out_of_ticks(e);
        assert!(budget.is_overdrawn(), "{mode:?}");
        within(budget.used(), 101_000, &format!("{mode:?}"));
    }
}

#[test]
fn a_thread_that_is_not_yieldable_runs_on_and_then_fails() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, 1_000, WhenSpent::Pause);
        assert_eq!(run_fn(&mut t, sum_loop(), &[num(50_000.0)]), Ok(vec![num(1_250_025_000.0)]), "{mode:?}");
        within(budget.used(), 50_000, &format!("{mode:?}"));

        let (mut t, budget) = budgeted(mode, 1_000, WhenSpent::Pause);
        budget.set_overdraft(100_000);
        out_of_ticks(run_fn(&mut t, sum_loop(), &[num(10_000_000.0)]).unwrap_err());
        within(budget.used(), 101_000, &format!("{mode:?}"));
    }
}

#[test]
fn many_short_runs_are_held_to_the_budget() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, 1_000, WhenSpent::Fail);
        let mut th = Thread::new();
        let f = sum_loop();
        let mut runs = 0;
        let e = loop {
            match call1(&mut t, &mut th, f.clone(), &[num(4.0)]) {
                Ok(v) => assert_eq!(v, num(10.0), "{mode:?}"),
                Err(e) => break e,
            }
            runs += 1;
            assert!(runs < 1_000, "{mode:?}: is not stopped");
        };
        out_of_ticks(e);
        assert!(runs > 100, "{mode:?}: stopped after {runs} runs");

        budget.refill(1_000);
        assert_eq!(call1(&mut t, &mut th, f.clone(), &[num(4.0)]), Ok(num(10.0)), "{mode:?}");
        budget.fail("too long without yielding");
        let failed = (0..3).find_map(|_| call1(&mut t, &mut th, f.clone(), &[num(4.0)]).err());
        assert!(matches!(&failed, Some(Value::Str(s)) if s.contains("too long")), "{mode:?}: {failed:?}");
        assert_eq!(call1(&mut t, &mut th, f.clone(), &[num(4.0)]), Ok(num(10.0)), "{mode:?}");
    }
}

/// Works for four milliseconds, for 4000 ticks.
fn work(_: &mut Toy, _: &mut Thread<Toy>, _: NativeCall) -> Result<NativeRet, Value> {
    let began = std::time::Instant::now();
    let worked = || lumen_os::time::cpu_time_ns(true).unwrap_or_else(|_| began.elapsed().as_nanos() as i128);
    let until = worked() + 4_000_000;
    while worked() < until {}
    Ok(NativeRet::Return(0))
}

#[test]
fn a_native_that_takes_long_is_paid_for_wherever_it_is() {
    /// `function(n) if work_first then work() end for i = 1, n do end if !work_first then work() end end`
    fn working(work_first: bool) -> Value {
        let mut b = Builder::<Toy>::new("working", 1, false);
        let f = b.konst(Value::Native(work));
        let call = |b: &mut Builder<Toy>| {
            b.load_k(4, f);
            b.abc(Op::Call, 4, 1, 1);
        };
        if work_first {
            call(&mut b);
        }
        b.abc(Op::Move, 1, 0, 0);
        b.load_int(2, 1).unwrap();
        b.load_int(3, 1).unwrap();
        let done = b.jump(Op::ForNPrep, 1);
        let body = b.pc();
        b.jump_to(Op::ForNLoop, 1, None, body).unwrap();
        b.here(done).unwrap();
        if !work_first {
            call(&mut b);
        }
        b.abc(Op::Return, 0, 1, 0);
        func(build(b))
    }
    for mode in MODES {
        for (work_first, turns) in [(true, 0.0), (false, 0.0), (true, 100.0), (false, 100.0)] {
            let (mut t, budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
            budget.count_time(true);
            let (mut th, f) = (Thread::new(), working(work_first));
            for run in 1..=5 {
                call1(&mut t, &mut th, f.clone(), &[num(turns)]).unwrap();
                let used = budget.used();
                assert!((run * 3_900..run * 40_000).contains(&used), "{mode:?} {work_first} {turns} {run}: {used}");
            }
        }
    }
}

/// A script goes on paying for its time after a native of it ran another script, with a budget of its own.
#[test]
fn a_script_in_a_script_has_its_own_time() {
    thread_local! {
        static INNER: std::cell::RefCell<Option<Toy>> = const { std::cell::RefCell::new(None) };
    }
    fn other(t: &mut Toy, th: &mut Thread<Toy>, call: NativeCall) -> Result<NativeRet, Value> {
        INNER.with_borrow_mut(|inner| run_fn(inner.as_mut().unwrap(), sum_loop(), &[num(10.0)])).unwrap();
        for _ in 0..4 {
            work(t, th, call)?;
        }
        Ok(NativeRet::Return(0))
    }
    let (mut outer, budget) = budgeted(JitMode::Off, u64::MAX, WhenSpent::Fail);
    let (inner, of_inner) = budgeted(JitMode::Off, u64::MAX, WhenSpent::Fail);
    budget.count_time(true);
    of_inner.count_time(true);
    INNER.set(Some(inner));
    run_fn(&mut outer, native_caller(other), &[]).unwrap();
    INNER.take();
    assert!((15_600..400_000).contains(&budget.used()), "{}", budget.used());
    assert!((1..10_000).contains(&of_inner.used()), "{}", of_inner.used());
}

/// What a native did asks for a poll. Without a budget it can wait, unless it was a lot: no loop leaves its code for it.
#[test]
fn work_without_a_budget_is_no_reason_to_leave_native_code() {
    use lumen_common::work;
    use std::cell::Cell;
    thread_local! {
        static ASKED: Cell<u32> = const { Cell::new(0) };
        static WORK: Cell<usize> = const { Cell::new(1 << 13) };
    }
    fn busy(_: &mut Toy, _: &mut Thread<Toy>, _: NativeCall) -> Result<NativeRet, Value> {
        work::calls(WORK.get());
        // SAFETY: the script that called this runs.
        ASKED.set(unsafe { &*work::counters().requests }.get());
        Ok(NativeRet::Return(0))
    }
    for mode in MODES {
        let (mut held, _budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
        run_fn(&mut held, native_caller(busy), &[]).unwrap();
        assert_ne!(ASKED.get() & work::POLL, 0, "{mode:?}");
        let mut free = Toy { jit: ToyJit(mode), ..Toy::default() };
        run_fn(&mut free, native_caller(busy), &[]).unwrap();
        assert_ne!(ASKED.get(), 0, "{mode:?}");
        assert_eq!(ASKED.get() & work::POLL, 0, "{mode:?}");
        WORK.set(1 << 20);
        run_fn(&mut free, native_caller(busy), &[]).unwrap();
        assert_ne!(ASKED.get() & work::POLL, 0, "{mode:?}");
        WORK.set(1 << 13);
    }
}

/// `function() f() end`
fn native_caller(f: fn(&mut Toy, &mut Thread<Toy>, NativeCall) -> Result<NativeRet, Value>) -> Value {
    let mut b = Builder::<Toy>::new("caller", 0, false);
    let f = b.konst(Value::Native(f));
    b.load_k(0, f);
    b.abc(Op::Call, 0, 1, 1);
    b.abc(Op::Return, 0, 1, 0);
    func(build(b))
}

#[test]
fn many_short_runs_reach_the_safepoint() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, u64::MAX, WhenSpent::Fail);
        let mut th = Thread::new();
        let f = sum_loop();
        for _ in 0..10_000 {
            assert_eq!(call1(&mut t, &mut th, f.clone(), &[num(4.0)]), Ok(num(10.0)), "{mode:?}");
        }
        assert!(t.safepoints >= 2, "{mode:?}: {} safepoints", t.safepoints);
        // Three to five turns each, by where a tier counts them, and the call.
        assert!((36_000..=62_000).contains(&budget.used()), "{mode:?}: {} ticks", budget.used());
    }
}

#[test]
fn fails_when_spent() {
    for mode in MODES {
        let (mut t, budget) = budgeted(mode, 10_000, WhenSpent::Fail);
        out_of_ticks(run_fn(&mut t, sum_loop(), &[num(10_000_000.0)]).unwrap_err());
        within(budget.used(), 10_000, &format!("{mode:?}"));
        budget.refill(10_000);
        assert_eq!(run_fn(&mut t, sum_loop(), &[num(100.0)]), Ok(vec![num(5050.0)]), "{mode:?}");

        let (mut t, budget) = budgeted(mode, 10_000, WhenSpent::Fail);
        let f = fib_closure(&mut t);
        out_of_ticks(run_fn(&mut t, f, &[num(35.0)]).unwrap_err());
        within(budget.used(), 10_000, &format!("{mode:?} recursion"));
    }
}
