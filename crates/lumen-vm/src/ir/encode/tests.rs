//! The allocation of registers, which needs no language. `tests/ir_encode.rs` runs what the encoder
//! writes.
use super::assign::{self, Assignment, Failure, Loc};
use super::live::{self, Live};
use super::rewrite::Work;
use super::fold;
use crate::ir::{Args, Arith, Builder, Const, Function, Module, Op};

fn work(f: Function) -> Work {
    let mut m = Module { functions: vec![f], init: vec![0], ..Module::default() };
    m.prepare().unwrap();
    m.fit();
    let mut w = Work::new(&m.functions[0]);
    fold::cover(&mut w);
    fold::thread_jumps(&mut w);
    fold::open_flows(&mut w).unwrap();
    w
}

fn color(w: &mut Work, limit: usize, spill: bool) -> Result<(Live, Assignment), String> {
    loop {
        fold::cover(w);
        let live = live::analyze(w, &[]).unwrap();
        let graph = assign::graph(w, &live);
        match assign::allocate(w, &live, &graph, limit, spill, false) {
            Ok(a) => return Ok((live, a)),
            Err(Failure::Windows(bad)) => fold::rebuild_calls(w, &bad)?,
            Err(Failure::Exhausted(why)) => return Err(why),
        }
    }
}

fn reg(l: Loc) -> usize {
    match l {
        Loc::Reg(c) => usize::from(c),
        other => panic!("{other:?}"),
    }
}

#[test]
fn both_sides_of_a_copy_share_a_register() {
    let mut b = Builder::new("f", 1);
    let t = b.reg();
    b.binary(t, Arith::Add, 0, Const::Int(1));
    b.copy(0, t);
    b.ret([0]);
    let mut w = work(b.finish().unwrap());
    let (_, a) = color(&mut w, 255, false).unwrap();
    assert_eq!(a.loc[t], a.loc[0]);
}

#[test]
fn a_named_variable_takes_the_result_it_is_copied_from() {
    let mut b = Builder::new("f", 1);
    let (sum, t) = (b.reg(), b.reg());
    b.constant(sum, Const::Int(0));
    let top = b.here();
    b.binary(t, Arith::Add, sum, 0);
    b.copy(sum, t);
    b.branch(0, true, top);
    b.ret([sum]);
    let mut f = b.finish().unwrap();
    f.locals.push(crate::ir::Local { name: "sum".into(), reg: sum, from: 0, to: f.code.len() });
    let mut w = work(f);
    let (_, a) = color(&mut w, 255, false).unwrap();
    assert_eq!(a.loc[t], a.loc[sum]);
}

#[test]
fn runs_stay_consecutive() {
    let mut b = Builder::new("f", 3);
    b.emit(Op::Concat { dst: 0, parts: vec![2, 0, 2] });
    b.ret([0]);
    let mut w = work(b.finish().unwrap());
    let (_, a) = color(&mut w, 255, false).unwrap();
    let parts = w.f.code.iter().find_map(|i| match &i.op { Op::Concat { parts, .. } => Some(parts.clone()), _ => None }).unwrap();
    assert_eq!(parts.len(), 3);
    for p in parts.windows(2) { assert_eq!(reg(a.loc[p[1]]), reg(a.loc[p[0]]) + 1); }
}

#[test]
fn parameters_keep_their_places() {
    let mut b = Builder::new("f", 3);
    let t = b.reg();
    b.binary(t, Arith::Add, 1, 2);
    b.binary(t, Arith::Add, t, 0);
    b.ret([t]);
    let mut w = work(b.finish().unwrap());
    let (_, a) = color(&mut w, 255, false).unwrap();
    assert_eq!((0..3).map(|p| a.loc[p]).collect::<Vec<_>>(), [Loc::Reg(0), Loc::Reg(1), Loc::Reg(2)]);
}

#[test]
fn what_lives_across_a_call_sits_below_its_window() {
    let mut b = Builder::new("f", 0);
    let (x, g, r) = (b.reg(), b.reg(), b.reg());
    b.constant(x, Const::Int(7));
    b.get_global(g, "g");
    b.call(r, g, Args::none());
    b.binary(r, Arith::Add, r, x);
    b.ret([r]);
    let mut w = work(b.finish().unwrap());
    let (live, a) = color(&mut w, 255, false).unwrap();
    let mut calls = 0;
    for (at, inst) in w.f.code.iter().enumerate() {
        let Op::Call { callee, .. } = &inst.op else { continue };
        calls += 1;
        for v in live.out(at).iter().filter(|v| !live.defs[at].contains(v)) {
            assert!(reg(a.loc[v]) < reg(a.loc[*callee]), "register {v} is alive across the call");
        }
    }
    assert_eq!(calls, 1);
}

#[test]
fn an_argument_that_is_needed_later_is_copied_into_a_window() {
    let mut b = Builder::new("f", 2);
    b.call(0, 0, [1]);
    b.binary(0, Arith::Add, 0, 1);
    b.ret([0]);
    let mut w = work(b.finish().unwrap());
    let (live, a) = color(&mut w, 255, false).unwrap();
    for (at, inst) in w.f.code.iter().enumerate() {
        let Op::Call { callee, args, .. } = &inst.op else { continue };
        for v in live.out(at).iter().filter(|v| !live.defs[at].contains(v)) {
            assert!(!args.regs.contains(&v) && v != *callee);
            assert!(reg(a.loc[v]) < reg(a.loc[*callee]));
        }
    }
}

#[test]
fn registers_past_the_limit_move_to_wide_ones() {
    let mut b = Builder::new("f", 0);
    let values: Vec<_> = (0..300).map(|_| b.reg()).collect();
    let sum = b.reg();
    for (n, &r) in values.iter().enumerate() { b.get_global(r, format!("g{n}")); }
    b.constant(sum, Const::Int(0));
    for &r in &values { b.binary(sum, Arith::Add, sum, r); }
    b.ret([sum]);
    let mut w = work(b.finish().unwrap());
    assert!(color(&mut w, 255, false).is_err());
    let (_, a) = color(&mut w, 240, true).unwrap();
    assert!(a.used <= 240);
    assert!(a.loc.iter().any(|l| matches!(l, Loc::Wide(_))));
    assert!(a.wide > 256);
}

#[test]
fn a_handler_keeps_what_it_reads_alive_in_the_guarded_part() {
    let mut b = Builder::new("f", 1);
    let (e, t) = (b.reg(), b.reg());
    let handler = b.label();
    b.enter(handler, e);
    b.constant(t, Const::Int(1));
    b.leave();
    b.ret([t]);
    b.bind(handler);
    b.binary(e, Arith::Add, e, 0);
    b.ret([e]);
    let mut w = work(b.finish().unwrap());
    let (live, a) = color(&mut w, 255, false).unwrap();
    assert!(live.entering(1).has(0));
    assert_ne!(a.loc[t], a.loc[0]);
}

#[test]
fn a_jump_to_a_jump_goes_to_its_end() {
    let mut b = Builder::new("f", 1);
    let (first, second, end) = (b.label(), b.label(), b.label());
    b.branch(0, true, first);
    b.constant(0, Const::Int(1));
    b.bind(first);
    b.jump(second);
    b.bind(second);
    b.jump(end);
    b.bind(end);
    b.ret([0]);
    let w = work(b.finish().unwrap());
    let end = w.f.code.iter().position(|i| matches!(i.op, Op::Return { .. })).unwrap();
    assert!(matches!(w.f.code[0].op, Op::Branch { to, .. } if to == end));
    assert!(w.f.code.iter().filter(|i| matches!(i.op, Op::Jump { .. })).count() <= 1);
}

/// A function with loops, a handler and variables that debuggers show.
fn branching() -> Work {
    let mut b = Builder::new("f", 3);
    let (sum, e) = (b.reg(), b.reg());
    b.constant(sum, Const::Int(0));
    for round in 0..6 {
        let top = b.here();
        let (t, u) = (b.reg(), b.reg());
        b.binary(t, Arith::Add, sum, round % 3);
        let skip = b.label();
        b.branch(1, true, skip);
        b.get_global(u, "g");
        b.call(u, u, [t, 2]);
        b.binary(sum, Arith::Add, u, t);
        b.bind(skip);
        b.branch(0, round % 2 == 0, top);
    }
    let handler = b.label();
    b.enter(handler, e);
    b.get_global(2, "g");
    b.call(sum, 2, Args::none());
    b.leave();
    b.ret([sum]);
    b.bind(handler);
    b.binary(e, Arith::Add, e, 1);
    b.ret([e]);
    work(b.finish().unwrap())
}

#[test]
fn lists_and_rows_of_live_registers_say_the_same() {
    let w = branching();
    let n = w.f.code.len();
    let show = |reg, from, to| crate::ir::Local { name: "v".into(), reg, from, to };
    for shown in [vec![], vec![show(3, 4, n), show(1, 0, 9), show(5, 7, 12), show(5, 12, 13), show(0, n - 1, n + 5)]] {
        let (rows, lists) = (live::sets(&w, &shown, true).unwrap(), live::sets(&w, &shown, false).unwrap());
        for at in 0..n {
            assert_eq!(rows.out(at).iter().collect::<Vec<_>>(), lists.out(at).iter().collect::<Vec<_>>(), "after {at}");
            for l in shown.iter().filter(|l| (l.from..l.to).contains(&at)) { assert!(lists.out(at).has(l.reg)); }
        }
        assert!(rows.starts().count() > 6);
        for at in rows.starts() {
            assert_eq!(rows.entering(at).iter().collect::<Vec<_>>(), lists.entering(at).iter().collect::<Vec<_>>(), "at {at}");
        }
    }
}
