//! The shared JIT front end on the toy language: speculation exits resume at the exact pc, OSR
//! enters running loops, throws from native code unwind through handlers, coroutines fall back
//! to the interpreter where they must.

mod support;

use std::rc::Rc;

use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::bytecode::*;
use lumen_vm::exec::{tier, Resume, Suspend};
use support::toy::*;

fn toy(mode: JitMode) -> Toy {
    Toy {
        jit: ToyJit(mode),
        ..Toy::default()
    }
}

fn s(x: &str) -> Value {
    Value::str(x)
}

fn proto_of(f: &Value) -> Rc<Proto<Toy>> {
    match f {
        Value::Func(c) => c.proto.clone(),
        _ => panic!("not a function"),
    }
}

fn field(t: &Value, k: &str) -> Value {
    match t {
        Value::Table(t) => t.borrow().map.get(k).cloned().unwrap_or_default(),
        _ => panic!("not a table"),
    }
}

fn table(items: &[Value]) -> Value {
    let t = Value::table();
    if let Value::Table(r) = &t {
        r.borrow_mut().arr = items.to_vec();
    }
    t
}

/// `f(t): t.n = t.n + 1; return t[0] + t[1]`. The add's operands come out of a table, so the
/// native code guards them to be numbers; strings take the toy's slow path (concatenation).
fn guarded_add() -> Value {
    let mut b = Builder::<Toy>::new("guarded_add", 1, false);
    let (n, one) = (b.konst(s("n")), b.konst(num(1.0)));
    b.keyed(Op::GetField, 1, 0, n);
    b.abc(Op::AddK, 1, 1, one as u8);
    b.keyed(Op::SetField, 1, 0, n);
    b.load_int(2, 0).unwrap();
    b.abc(Op::GetIndex, 2, 0, 2);
    b.load_int(3, 1).unwrap();
    b.abc(Op::GetIndex, 3, 0, 3);
    b.abc(Op::Add, 4, 2, 3);
    b.abc(Op::Return, 4, 2, 0);
    func(build(b))
}

#[test]
fn guard_failure_resumes_at_the_exact_pc() {
    let mut toy = toy(JitMode::Eager);
    let f = guarded_add();
    let t = table(&[num(2.0), num(3.0)]);
    t_set_n(&t, 0.0);
    assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&t)), Ok(vec![num(5.0)]));
    let p = proto_of(&f);
    assert!(p.jit.has_code());
    // The guard on the add fails: the interpreter runs the add (and only the add) again.
    let u = table(&[s("a"), s("b")]);
    t_set_n(&u, 0.0);
    assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab")]));
    assert_eq!(field(&u, "n"), num(1.0), "the ops before the guard ran once");
    assert!(p.jit.has_code(), "one failure keeps the code");
    // Failing again and again widens the add to the generic path in a recompile.
    for i in 0..tier::DEOPT_LIMIT + 1 {
        assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab")]));
        assert_eq!(field(&u, "n"), num(i as f64 + 2.0));
    }
    assert_eq!(p.jit.compiles(), 2);
    assert!(p.jit.has_code());
    assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab")]));
    assert_eq!(run_fn(&mut toy, f, std::slice::from_ref(&t)), Ok(vec![num(5.0)]));
}

fn t_set_n(t: &Value, n: f64) {
    if let Value::Table(r) = t {
        r.borrow_mut().map.insert("n".into(), num(n));
    }
}

/// An entry guard: the parameter was a number when the code was compiled.
#[test]
fn entry_guards_fall_back_and_recompile() {
    let mut toy = toy(JitMode::Eager);
    let mut b = Builder::<Toy>::new("inc", 1, false);
    let one = b.konst(num(1.0));
    b.abc(Op::AddK, 1, 0, one as u8);
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    assert_eq!(run_fn(&mut toy, f.clone(), &[num(1.0)]), Ok(vec![num(2.0)]));
    let p = proto_of(&f);
    assert!(p.jit.has_code());
    for _ in 0..tier::MAX_ENTRY_FAILS {
        let e = run_fn(&mut toy, f.clone(), &[s("x")]).unwrap_err();
        assert!(matches!(e, Value::Str(m) if m.contains("arithmetic")));
    }
    // Recompiled with the parameter boxed.
    assert_eq!(run_fn(&mut toy, f.clone(), &[num(41.0)]), Ok(vec![num(42.0)]));
    assert!(p.jit.has_code() && p.jit.compiles() == 2);
}

/// `sum(n): s = 0; for i = 1, n do s = s + i end; return s`, called once: the loop is compiled
/// at a tick boundary of its backedge counter and entered there, in the middle of the loop.
#[test]
fn osr_enters_a_running_loop() {
    let mut toy = toy(JitMode::On);
    let f = sum_loop();
    let n = 10_000.0;
    assert_eq!(run_fn(&mut toy, f.clone(), &[num(n)]), Ok(vec![num(n * (n + 1.0) / 2.0)]));
    let p = proto_of(&f);
    assert!(p.jit.has_code());
    assert_eq!(p.tier.calls.get(), 1, "entered once, by the interpreter");
    assert!(p.tier.ticks.get() as usize >= tier::TICK_MASK as usize);

    // A while loop (compare-and-jump, `JumpBack`) whose accumulator is a string until the
    // loop's middle: the compile then sees a number, and so do later entries.
    let mut b = Builder::<Toy>::new("while", 1, false);
    let one = b.konst(num(1.0));
    b.load_int(1, 0).unwrap();
    b.load_int(2, 1).unwrap();
    let head = b.pc();
    let exit = b.cmp_jump(Op::JumpIfGt, 2, 0, false);
    b.abc(Op::Add, 1, 1, 2);
    b.abc(Op::AddK, 2, 2, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let w = func(build(b));
    let mut off = self::toy(JitMode::Off);
    for n in [3_000.0, 5_000.0] {
        let want = run_fn(&mut off, w.clone(), &[num(n)]);
        assert_eq!(run_fn(&mut toy, w.clone(), &[num(n)]), want);
    }
    assert!(proto_of(&w).jit.has_code());
}

/// A loop over a table whose items turn into strings halfway: the native loop exits at the
/// add, the interpreter takes the slow path, and the next backedge enters the code again.
#[test]
fn osr_reenters_after_an_exit() {
    let mut b = Builder::<Toy>::new("tsum", 2, false);
    b.load_int(2, 0).unwrap();
    b.abc(Op::Move, 3, 1, 0);
    b.load_int(4, 1).unwrap();
    b.load_int(5, 0).unwrap();
    let exit = b.jump(Op::ForNPrep, 3);
    let body = b.pc();
    b.abc(Op::GetIndex, 6, 0, 5);
    b.abc(Op::Add, 2, 2, 6);
    b.jump_to(Op::ForNLoop, 3, None, body).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 2, 2, 0);
    let f = func(build(b));
    let mut items: Vec<Value> = (0..3000).map(|i| num(i as f64)).collect();
    items[2000] = s("x");
    let t = table(&items);
    let mut on = toy(JitMode::On);
    let mut off = toy(JitMode::Off);
    let want = run_fn(&mut off, f.clone(), &[t.clone(), num(2999.0)]);
    assert!(matches!(&want, Err(Value::Str(m)) if m.contains("arithmetic")));
    assert_eq!(run_fn(&mut on, f.clone(), &[t.clone(), num(2999.0)]), want);
    assert_eq!(run_fn(&mut on, f.clone(), &[t, num(1999.0)]), Ok(vec![num(1999.0 * 2000.0 / 2.0)]));
    assert!(proto_of(&f).jit.has_code());
}

/// `f(n, k): try for i = 1, n do s = s + i; if i == k then error(s) end end return s
/// catch e return "caught", e end`.
fn throwing_loop() -> Value {
    let mut b = Builder::<Toy>::new("throwing_loop", 2, false);
    let (err, caught) = (b.konst(native(n_error)), b.konst(s("caught")));
    let catch = b.jump(Op::PushHandler, 2);
    b.load_int(3, 0).unwrap();
    b.abc(Op::Move, 4, 0, 0);
    b.load_int(5, 1).unwrap();
    b.load_int(6, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 4);
    let body = b.pc();
    b.abc(Op::Add, 3, 3, 6);
    let skip = b.cmp_jump(Op::JumpIfEq, 6, 1, true);
    b.load_k(7, err);
    b.abc(Op::Move, 8, 3, 0);
    b.abc(Op::Call, 7, 2, 1);
    b.here(skip).unwrap();
    b.jump_to(Op::ForNLoop, 4, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::PopHandler, 0, 0, 0);
    b.abc(Op::Return, 3, 2, 0);
    b.here(catch).unwrap();
    b.load_k(3, caught);
    b.abc(Op::Move, 4, 2, 0);
    b.abc(Op::Return, 3, 3, 0);
    func(build(b))
}

fn native(f: NativeFn) -> Value {
    Value::Native(f)
}

#[test]
fn throws_from_native_code_unwind_through_handlers() {
    let f = throwing_loop();
    for mode in [JitMode::Eager, JitMode::On] {
        let mut t = toy(mode);
        let mut off = toy(JitMode::Off);
        for (n, k) in [(10.0, 4.0), (5000.0, 3000.0), (5000.0, -1.0)] {
            let want = run_fn(&mut off, f.clone(), &[num(n), num(k)]);
            assert_eq!(run_fn(&mut t, f.clone(), &[num(n), num(k)]), want, "{mode:?} {n} {k}");
        }
        assert_eq!(t.trace, off.trace, "{mode:?}: throw sites");
    }
    assert!(proto_of(&f).jit.has_code());

    // A callee's native code throws (arithmetic on a string) two frames below a handler.
    let mut h = Builder::<Toy>::new("h", 1, false);
    let one = h.konst(num(1.0));
    h.line(7);
    h.abc(Op::SubK, 1, 0, one as u8);
    h.abc(Op::Return, 1, 2, 0);
    let h = func(build(h));
    let mut mid = Builder::<Toy>::new("mid", 1, false);
    let hk = mid.konst(h);
    mid.line(3);
    mid.load_k(1, hk);
    mid.abc(Op::Move, 2, 0, 0);
    mid.line(4);
    mid.abc(Op::Call, 1, 2, 2);
    mid.abc(Op::Return, 1, 2, 0);
    let mid = func(build(mid));
    let mut p = Builder::<Toy>::new("protect", 1, false);
    let mk = p.konst(mid);
    let catch = p.jump(Op::PushHandler, 1);
    p.load_k(2, mk);
    p.abc(Op::Move, 3, 0, 0);
    p.abc(Op::Call, 2, 2, 2);
    p.abc(Op::PopHandler, 0, 0, 0);
    p.abc(Op::Return, 2, 2, 0);
    p.here(catch).unwrap();
    p.abc(Op::Return, 1, 2, 0);
    let protect = func(build(p));
    let (mut on, mut off) = (toy(JitMode::Eager), toy(JitMode::Off));
    for arg in [num(5.0), s("x"), num(6.0), s("y")] {
        let want = run_fn(&mut off, protect.clone(), std::slice::from_ref(&arg));
        assert_eq!(run_fn(&mut on, protect.clone(), std::slice::from_ref(&arg)), want);
    }
    assert_eq!(on.trace, off.trace);
    assert_eq!(on.trace[0], ("h".into(), 7, true));
    assert_eq!(on.trace[1], ("mid".into(), 4, false));
}

/// `gen(n): for i = 1, n do yield(i * 2) end; return -1`, with `Yield` ops (`op`) or a yielding
/// native (`native`).
fn yielding_loop(via_native: bool) -> Value {
    let mut b = Builder::<Toy>::new("gen", 1, false);
    let (two, y) = (b.konst(num(2.0)), b.konst(native(n_yield)));
    b.abc(Op::Move, 1, 0, 0);
    b.load_int(2, 1).unwrap();
    b.load_int(3, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 1);
    let body = b.pc();
    if via_native {
        b.load_k(4, y);
        b.abc(Op::MulK, 5, 3, two as u8);
        b.abc(Op::Call, 4, 2, 1);
    } else {
        b.abc(Op::MulK, 4, 3, two as u8);
        b.abc(Op::Yield, 4, 2, 1);
    }
    b.jump_to(Op::ForNLoop, 1, None, body).unwrap();
    b.here(done).unwrap();
    b.load_int(4, -1).unwrap();
    b.abc(Op::Return, 4, 2, 0);
    func(build(b))
}

#[test]
fn coroutines_yield_from_compiled_frames_through_the_interpreter() {
    for via_native in [false, true] {
        for mode in [JitMode::Eager, JitMode::On] {
            let mut t = toy(mode);
            let g = yielding_loop(via_native);
            let n = 3000;
            let mut co = coroutine(&mut t, g.clone(), &[num(n as f64)]).unwrap();
            for i in 1..=n {
                match co.resume(&mut t, Resume::Next(Value::Nil)) {
                    Suspend::Yield(v) => assert_eq!(v, num(2.0 * i as f64)),
                    other => panic!("{via_native} {mode:?}: step {i}: {}", describe(other)),
                }
            }
            match co.resume(&mut t, Resume::Next(Value::Nil)) {
                Suspend::Done(v) => assert_eq!(v, num(-1.0)),
                other => panic!("{}", describe(other)),
            }
            assert!(proto_of(&g).jit.has_code(), "{via_native} {mode:?}");
            // Outside a coroutine the same code still refuses to yield.
            let e = run_fn(&mut t, g, &[num(2.0)]).unwrap_err();
            assert!(matches!(e, Value::Str(m) if m.contains("yield outside")));
        }
    }
}

fn describe(s: Suspend<Value>) -> String {
    match s {
        Suspend::Yield(v) => format!("yield {v:?}"),
        Suspend::Await(v) => format!("await {v:?}"),
        Suspend::Done(v) => format!("done {v:?}"),
        Suspend::Throw(v) => format!("throw {v:?}"),
    }
}

/// Extension ops: the toy lowers none, so each exits to the interpreter at its pc and the loop
/// enters the code again at its next backedge.
#[test]
fn extension_ops_exit_to_the_interpreter() {
    // f(n): s = 0; for i = 1, n do s = EXT_ADDI(s, 2) end; return s
    let mut b = Builder::<Toy>::new("ext_loop", 1, false);
    b.load_int(1, 0).unwrap();
    b.abc(Op::Move, 2, 0, 0);
    b.load_int(3, 1).unwrap();
    b.load_int(4, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 2);
    let body = b.pc();
    b.ext(EXT_ADDI, 1, 1, 2);
    b.jump_to(Op::ForNLoop, 2, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    let mut t = toy(JitMode::Eager);
    assert_eq!(run_fn(&mut t, f.clone(), &[num(5000.0)]), Ok(vec![num(10_000.0)]));
    assert!(proto_of(&f).jit.has_code(), "structural exits do not retire code");
}
