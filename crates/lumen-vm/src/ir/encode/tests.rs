//! The allocation of registers, which needs no language. `tests/ir_encode.rs` runs what the encoder
//! writes.
use super::assign::{self, Assignment, Failure, Loc};
use super::live::{self, Live};
use super::rewrite::Work;
use super::{fold, webs};
use crate::ir::{Args, Arith, Builder, Const, Function, Module, Op, Results};

fn work(f: Function) -> Work {
    let mut m = Module { functions: vec![f], init: vec![0], ..Module::default() };
    m.prepare().unwrap();
    m.fit();
    let mut w = Work::new(&m.functions[0]);
    fold::cover(&mut w);
    fold::thread_jumps(&mut w);
    fold::open_flows(&mut w).unwrap();
    webs::split(&mut w, None).unwrap();
    fold::in_place(&mut w, 0);
    w
}

fn color(w: &mut Work, limit: usize, spill: bool) -> Result<(Live, Assignment), String> {
    loop {
        fold::cover(w);
        let live = live::analyze(w, &[]).unwrap();
        let graph = assign::graph(w, &live, usize::MAX).unwrap();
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

/// `for ... in f(g()) do if h(v) then h(v, g()) end end`, where `f` gives three values.
#[test]
fn results_of_a_call_do_not_reach_into_the_window_of_another() {
    let mut b = Builder::new("f", 1);
    let at = b.regs(6);
    let (f, g, h) = (b.regs(3), b.reg(), b.regs(2));
    b.get_global(f, "f");
    b.get_global(g, "g");
    b.emit(Op::Call { callee: g, receiver: None, args: Args::none(), results: Results::Open });
    b.emit(Op::Call { callee: f, receiver: None, args: Args { regs: vec![], open: true }, results: Results::To { first: f, count: 3 } });
    for k in 0..3 { b.copy(at + k, f + k); }
    let next = b.label();
    b.emit(Op::ForInPrep { at, to: next });
    let top = b.here();
    b.get_global(h, "h");
    b.copy(h + 1, at + 4);
    b.call(h, h, [h + 1]);
    b.branch(h, false, next);
    b.get_global(h, "h");
    b.copy(h + 1, at + 4);
    b.get_global(g, "g");
    b.emit(Op::Call { callee: g, receiver: None, args: Args::none(), results: Results::Open });
    b.emit(Op::Call { callee: h, receiver: None, args: Args { regs: vec![h + 1], open: true }, results: Results::To { first: h, count: 0 } });
    b.bind(next);
    b.emit(Op::ForInNext { at, count: 2 });
    b.emit(Op::ForInLoop { at, body: top });
    b.ret([0]);
    let mut w = work(b.finish().unwrap());
    fold::place_open(&mut w).unwrap();
    color(&mut w, 252, false).unwrap();
}

#[test]
fn a_window_has_room_for_more_results_than_arguments() {
    let mut b = Builder::new("f", 1);
    let (x, y) = (b.regs(3), b.regs(3));
    b.emit(Op::Call { callee: 0, receiver: None, args: Args::none(), results: Results::To { first: x, count: 3 } });
    b.emit(Op::Call { callee: 0, receiver: None, args: Args::none(), results: Results::To { first: y, count: 3 } });
    b.ret([x, y, y + 2]);
    let mut w = work(b.finish().unwrap());
    let calls: Vec<usize> = (0..w.f.code.len()).filter(|&at| matches!(w.f.code[at].op, Op::Call { .. })).collect();
    fold::rebuild_calls(&mut w, &calls).unwrap();
    let firsts: Vec<usize> = w.f.code.iter().filter_map(|i| match i.op { Op::Call { results: Results::To { first, .. }, .. } => Some(first), _ => None }).collect();
    assert_eq!(firsts.len(), 2);
    assert!(firsts[0].abs_diff(firsts[1]) >= 3, "{firsts:?}");
    let calls: Vec<usize> = (0..w.f.code.len()).filter(|&at| matches!(w.f.code[at].op, Op::Call { .. })).collect();
    assert!(fold::rebuild_calls(&mut w, &calls).is_err(), "a call has only one window of its own");
}

/// `f(a, 1, g(2), a.x and 3)`, and `f` again: only what is needed later is copied.
#[test]
fn values_for_a_call_are_computed_in_its_window() {
    let mut b = Builder::new("f", 2);
    let (one, g, three, out) = (b.reg(), b.regs(2), b.reg(), b.reg());
    b.constant(one, Const::Int(1));
    b.get_global(g, "g");
    b.constant(g + 1, Const::Int(2));
    b.call(g, g, [g + 1]);
    b.copy(three, 1);
    let end = b.label();
    b.branch(three, false, end);
    b.constant(three, Const::Int(3));
    b.bind(end);
    b.call(out, 0, [1, one, g, three]);
    b.call(out, 0, [out]);
    b.ret([out]);
    let mut w = work(b.finish().unwrap());
    let (_, a) = color(&mut w, 255, false).unwrap();
    let moves = w.f.code.iter().filter(|i| matches!(i.op, Op::Copy { dst, src } if a.loc[dst] != a.loc[src])).count();
    assert_eq!(moves, 4, "the callee twice, the argument that is a parameter, and what `and` tests");
}

/// The value of a loop's last turn, and one that a handler may find, stay where they are.
#[test]
fn values_that_more_than_the_call_reads_stay_out_of_its_window() {
    let mut b = Builder::new("f", 2);
    let (kept, n) = (b.reg(), b.reg());
    b.constant(kept, Const::Int(1));
    b.constant(n, Const::Int(2));
    let top = b.here();
    b.call(n, 0, [1, kept]);
    b.branch(n, true, top);
    b.ret([n]);
    let mut w = work(b.finish().unwrap());
    let (live, a) = color(&mut w, 255, false).unwrap();
    let at = w.f.code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
    let Op::Call { args, .. } = &w.f.code[at].op else { unreachable!() };
    assert!(live.out(at).has(kept) && args.regs.iter().all(|&r| r != kept && a.loc[r] != a.loc[kept]));
}

/// `local x = g; if c then x = x(1) end; f(c, x)`: the call that is skipped does not leave the argument.
#[test]
fn a_result_that_is_not_always_there_is_copied_where_the_paths_meet() {
    let mut b = Builder::new("f", 2);
    let (x, one, out) = (b.reg(), b.reg(), b.reg());
    b.get_global(x, "g");
    let end = b.label();
    b.branch(1, false, end);
    b.constant(one, Const::Int(1));
    b.call(x, x, [one]);
    b.bind(end);
    b.call(out, 0, [1, x]);
    b.ret([out]);
    let mut w = work(b.finish().unwrap());
    let calls: Vec<usize> = (0..w.f.code.len()).filter(|&at| matches!(w.f.code[at].op, Op::Call { .. })).collect();
    let Op::Call { args, .. } = &w.f.code[calls[1]].op else { unreachable!() };
    let copy = w.f.code[..calls[1]].iter().rposition(|i| matches!(i.op, Op::Copy { dst, .. } if dst == args.regs[1])).unwrap();
    assert!(copy > calls[0]);
    let skipped = w.f.code.iter().find_map(|i| match i.op { Op::Branch { to, .. } => Some(to), _ => None }).unwrap();
    assert!(skipped <= copy, "the path around the call copies as well");
    color(&mut w, 255, false).unwrap();
}

/// `f(o:m(), o:m(), ...)` and `f(g(), g(), ...)` with as many arguments as a frame has room for.
#[test]
fn many_arguments_that_are_calls_fit_a_frame() {
    for method in [false, true] {
        let mut b = Builder::new("f", 2);
        let out = b.reg();
        let mut args = vec![];
        for _ in 0..240 {
            let r = b.regs(2);
            let given = if method { b.emit(Op::Method { dst: r, on: 1, name: Const::from("m") }); vec![r + 1] } else { b.get_global(r, "g"); vec![] };
            b.call(r, r, given);
            args.push(r);
        }
        b.call(out, 0, args);
        b.ret([out]);
        let mut w = work(b.finish().unwrap());
        let (_, a) = color(&mut w, 252, false).unwrap();
        assert!(a.used < 252);
        let moves = w.f.code.iter().filter(|i| matches!(i.op, Op::Copy { dst, src } if a.loc[dst] != a.loc[src])).count();
        assert!(moves <= 3, "{moves}");
    }
}

#[test]
fn scratch_counts_a_register_once_and_skips_consecutive_call_operands() {
    let mut b = Builder::new("f", 4);
    b.binary(0, Arith::Add, 0, 0);
    b.call(3, 0, [1, 2]);
    b.ret([3]);
    let w = Work::new(&b.finish().unwrap());
    let live = live::analyze(&w, &[]).unwrap();
    assert_eq!(super::scratch_need(&w, &live), super::TEMPS + 1);
}

#[test]
fn interval_allocation_keeps_live_values_apart_across_calls_handlers_and_back_edges() {
    let mut b = Builder::new("loop", 1);
    let values: Vec<_> = (0..240).map(|_| b.reg()).collect();
    for (n, &r) in values.iter().enumerate() { b.get_global(r, format!("g{n}")); }
    let top = b.here();
    let (callee, first, second, error) = (b.reg(), b.reg(), b.reg(), b.reg());
    let handler = b.label();
    b.enter(handler, error);
    let temps = b.regs(32);
    b.emit(Op::Clear { first: temps, count: 32 });
    b.get_global(callee, "call");
    b.copy(first, values[0]);
    b.copy(second, values[1]);
    b.call(callee, callee, [first, second]);
    let mut result = callee;
    for &r in &values {
        let next = b.reg();
        b.binary(next, Arith::Add, result, r);
        result = next;
    }
    b.leave();
    b.branch(0, true, top);
    b.ret([result]);
    b.bind(handler);
    b.ret([values[0]]);
    let mut w = Work::new(&b.finish().unwrap());
    let needs = super::Needs::new(|_| true, None, false, true);
    let (live, a, scratch) = super::place(&mut w, &needs).unwrap();
    assert!(live.pressure() > scratch && live.pressure() < 256 - super::TEMPS);
    assert!(a.raise && a.wide > 256 && a.used <= scratch);
    assert_eq!(a.loc[0], Loc::Reg(0));
    assert!(matches!(a.loc[error], Loc::Reg(_)));
    assert_ne!(a.loc[error], a.loc[values[0]]);
    assert_eq!(reg(a.loc[first]), reg(a.loc[callee]) + 1);
    assert_eq!(reg(a.loc[second]), reg(a.loc[first]) + 1);
    for at in 0..w.f.code.len() {
        let mut occupied = vec![None; a.wide];
        for r in live.out(at).iter().chain(live.uses[at].iter().chain(&live.defs[at]).copied()) {
            let slot = match a.loc[r] { Loc::Reg(c) => c as usize, Loc::Wide(c) => c as usize, Loc::Unused => panic!() };
            if let Some(old) = occupied[slot].replace(r) { assert_eq!(old, r, "at {at}"); }
        }
    }
    w.f.traits.generator = true;
    assert!(assign::intervals(&w, &live, scratch).is_none());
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
    let linear = assign::intervals(&w, &live, 240).unwrap();
    let caught = live.caught.iter().flatten().next().unwrap();
    assert!(matches!(linear.loc[caught.value], Loc::Reg(_)));
    assert_ne!(linear.loc[caught.value], linear.loc[0]);
    assert_ne!(linear.loc[t], linear.loc[0]);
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
fn splitting_and_allocation_agree_on_join_inputs() {
    let mut w = branching();
    for regs in [w.f.regs, 900] {
        w.f.regs = regs;
        let inputs = live::entries(&w).unwrap();
        let full = live::analyze(&w, &[]).unwrap();
        for at in full.starts() {
            assert_eq!(inputs.entering(at).iter().collect::<Vec<_>>(), full.entering(at).iter().collect::<Vec<_>>(), "at {at}");
        }
    }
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
        let locations = |live: &Live| {
            let graph = assign::graph(&w, live, usize::MAX).unwrap();
            let Ok(a) = assign::allocate(&w, live, &graph, 240, true, true) else { panic!("could not place the registers") };
            a.loc
        };
        assert_eq!(locations(&rows), locations(&lists));
    }
}

/// `local v = 1; if not k then v = f() end; t[k] = v`, with a second call before the last when `across`: where the
/// value that is stored is, and where the first call left it. Without the other value the copy to `v` would go before
/// registers are given out.
fn stored_result(across: bool) -> (Loc, Loc) {
    let mut b = Builder::new("f", 2);
    let (x, r, v, s) = (b.reg(), b.reg(), b.reg(), b.reg());
    let given = b.label();
    b.constant(v, Const::Int(1));
    b.branch(1, true, given);
    // Keeps the window of the first call above the register that is free for `v` afterwards.
    b.constant(x, Const::Int(7));
    b.get_global(r, "f");
    b.call(r, r, Args::none());
    b.set_global("x", x);
    b.copy(v, r);
    b.bind(given);
    let key = if across {
        b.get_global(s, "g");
        b.call(s, s, Args::none());
        s
    } else {
        1
    };
    b.emit(Op::SetIndex { on: 0, key, src: v });
    // Nothing else can have the register of the parameter before.
    b.set_global("y", 1);
    b.ret(Args::none());
    let mut w = work(b.finish().unwrap());
    let (_, a) = color(&mut w, 255, false).unwrap();
    let left = w.f.code.iter().find_map(|i| match i.op { Op::Call { results: Results::To { first, .. }, .. } => Some(first), _ => None }).unwrap();
    let stored = w.f.code.iter().find_map(|i| match i.op { Op::SetIndex { src, .. } => Some(src), _ => None }).unwrap();
    (a.loc[stored], a.loc[left])
}

#[test]
fn a_result_that_is_only_stored_stays_where_the_call_left_it() {
    let (stored, left) = stored_result(false);
    assert_eq!(stored, left);
}

#[test]
fn a_result_that_is_alive_across_another_call_leaves_the_window() {
    let (stored, left) = stored_result(true);
    assert_ne!(stored, left);
}
