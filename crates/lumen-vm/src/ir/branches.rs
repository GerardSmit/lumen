//! Takes out tests whose outcome is known, and jumps that lead nowhere.
//!
//! - What a branch tested is known behind it, on both ways: whether a register holds nil, null, a hole, or something
//!   that counts as true. A later test that asks the same goes one way. So does a test for a hole of a value that is
//!   none, which bodies that were put in place of calls have for each argument that can be missing.
//! - A comparison with nil or a hole gives a constant where it is known what the other one holds. What takes the place
//!   of nil and null ([`Intrinsic::NilToGlobals`]) does nothing where a register holds neither.
//! - Counters made by incrementing whole doubles remain whole, and a nonnegative one that only goes up never
//!   goes below zero. This also settles tests in a body put in place of a call.
//! - A test that only the next branch reads becomes part of that branch.
//! - A branch to a jump goes where that goes. A jump to what follows goes, and a branch around a jump takes its place.
//! - A branch or jump ahead to a test whose outcome is known on that way goes where the test goes.
//! - A jump ahead to a test of what was made right before it asks that itself, so that each way knows what it tests.
//!
//! Whether something counts as true can change while a register holds it, when tables count as false without
//! elements or a hook decides. Nothing is kept about that then.
use super::live::{entered, inputs, pads, Ends};
use super::{prune, Compare, Const, Flow, Function, Hook, Intrinsic, Module, Op, Reg, Rules};
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, stay as they are.
const MOST_CODE: usize = 10_000;
const MOST_REGS: usize = 2_000;
const ROUNDS: usize = 4;

pub(crate) fn module(m: &mut Module) {
    let steady = !m.library.hooks.iter().any(|(h, _)| matches!(h, Hook::Truth | Hook::Len)) && !m.rule_sets().iter().any(|r| r.has(Rules::FALSY_EMPTY_TABLE));
    let fits = |f: &&mut Function| !f.traits.elsewhere && !f.code.is_empty() && f.code.len() <= MOST_CODE && f.regs <= MOST_REGS;
    lumen_os::parallel::each(m.functions.iter_mut().filter(fits), super::MUCH, |f| f.code.len(), |f| function(f, steady));
}

fn function(f: &mut Function, steady: bool) {
    for _ in 0..ROUNDS {
        let joined = join(f);
        let settled = settle(f, steady).unwrap_or(false);
        let jumped = jumps(f);
        let repeated = repeat(f);
        if !joined && !settled && !jumped && !repeated { break; }
        if let Ok(reached) = prune::reachable(f) { prune::function(f, &reached); }
    }
}

/// What is known of the value in a register, as bits.
type Facts = u16;
const NIL: Facts = 1;
const NOT_NIL: Facts = 2;
/// Nil or null.
const EMPTY: Facts = 4;
const NOT_NULL: Facts = 8;
const HOLE: Facts = 16;
const NOT_HOLE: Facts = 32;
const TRUE: Facts = 64;
const FALSE: Facts = 128;
/// The initializer that the last [`Op::Instance`] gave, and its object, which is there when the initializer is.
const INITIALIZER: Facts = 256;
const INSTANCE: Facts = 512;
/// Facts about doubles alone. An integer with a fixed width can wrap through zero.
const WHOLE: Facts = 1024;
const NONNEGATIVE: Facts = 2048;
const ZERO: Facts = 4096;

type Known = BTreeMap<Reg, Facts>;

fn facts(known: &Known, r: Reg) -> Facts { known.get(&r).copied().unwrap_or(0) }

fn of_constant(c: &Const) -> Facts {
    match c {
        Const::Nil => NIL | EMPTY | NOT_HOLE | FALSE,
        Const::Null => NOT_NIL | EMPTY | NOT_HOLE | FALSE,
        Const::Hole => HOLE | FALSE,
        Const::Bool(yes) => of_bool(*yes),
        Const::Num(x) if x.is_finite() => {
            let mut f = NOT_NIL | NOT_NULL | NOT_HOLE;
            if x.trunc() == *x { f |= WHOLE; }
            if *x >= 0.0 { f |= NONNEGATIVE; }
            if *x == 0.0 { f |= ZERO; }
            f
        }
        _ => NOT_NIL | NOT_NULL | NOT_HOLE,
    }
}

fn of_bool(yes: bool) -> Facts { NOT_NIL | NOT_NULL | NOT_HOLE | if yes { TRUE } else { FALSE } }

fn either(f: Facts, yes: Facts, no: Facts) -> Option<bool> {
    if f & yes != 0 { Some(true) } else if f & no != 0 { Some(false) } else { None }
}

/// What a test gives, when the operands settle it.
fn compared(known: &Known, op: &Op) -> Option<bool> {
    let (op, x, y) = match *op {
        Op::Library { id, ref args, .. } => {
            let &[r] = args.as_slice() else { return None };
            if facts(known, r) & WHOLE == 0 { return None; }
            return match id {
                Intrinsic::IsInteger | Intrinsic::IsFinite => Some(true),
                Intrinsic::IsNan | Intrinsic::IsInfinite => Some(false),
                _ => None,
            };
        }
        Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. } => (op, facts(known, lhs), facts(known, rhs)),
        _ => return None,
    };
    match op {
        Compare::Ge | Compare::Lt if x & NONNEGATIVE != 0 && y & ZERO != 0 => return Some(op == Compare::Ge),
        Compare::Le | Compare::Gt if x & ZERO != 0 && y & NONNEGATIVE != 0 => return Some(op == Compare::Le),
        Compare::Strict | Compare::Same => {}
        _ => return None,
    }
    [(x, y), (y, x)].into_iter().find_map(|(x, y)| {
        if y & HOLE != 0 { either(x, HOLE, NOT_HOLE) } else if y & NIL != 0 { either(x, NIL, NOT_NIL) } else { None }
    })
}

/// What the operation leaves in the registers it writes.
fn made(op: &Op) -> Facts {
    match op {
        Op::Const { value, .. } => of_constant(value),
        // The same ones as `inline::holes`.
        Op::GetCapture { .. } | Op::CaptureOf { .. } | Op::GetCell { unset: true, .. } | Op::GetStatic { unset: true, .. } | Op::Method { .. } => 0,
        Op::New { .. } | Op::NewSized { .. } | Op::Closure { .. } | Op::IsKind { .. } | Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::Intact { .. } | Op::RunsNative { .. } | Op::Compare { .. }
        | Op::Truth { .. } => NOT_NIL | NOT_NULL | NOT_HOLE,
        _ => NOT_HOLE,
    }
}

fn apply(known: &mut Known, op: &Op, tested: &BTreeSet<Reg>) {
    let new = match op {
        // The register of the exception is written where the handler starts.
        Op::Enter { .. } => return,
        Op::Copy { src, .. } => facts(known, *src),
        Op::Increment { src, by, .. } => {
            // Adding an i32 to a finite whole double cannot overflow to infinity:
            // even at the largest finite value it is much less than half an ulp.
            // Rounding above the exact integer range still gives a whole double.
            let keep = WHOLE | if *by >= 0 { NONNEGATIVE } else { 0 } | if *by == 0 { ZERO } else { 0 };
            let f = facts(known, *src) & keep;
            if f == 0 { NOT_HOLE } else { f | NOT_NIL | NOT_NULL | NOT_HOLE }
        }
        Op::Instance { dst, init, .. } => {
            for f in known.values_mut() { *f &= !(INITIALIZER | INSTANCE); }
            for (r, new) in [(dst, INSTANCE), (init, INITIALIZER)] {
                if tested.contains(r) { known.insert(*r, new | NOT_HOLE); }
            }
            return;
        }
        op => compared(known, op).map_or_else(|| made(op), of_bool),
    };
    op.visit(&mut |r, written| if written && tested.contains(&r) {
        if new == 0 { known.remove(&r); } else { known.insert(r, new); }
    });
}

/// The register that a branch tests, with what holds where the test says yes and where it says no.
fn test(known: &Known, op: &Op, steady: bool) -> Option<(Reg, Facts, Facts)> {
    Some(match *op {
        Op::Branch { test, .. } => if steady { (test, TRUE | NOT_NIL | NOT_NULL | NOT_HOLE, FALSE) } else { (test, NOT_NIL | NOT_NULL | NOT_HOLE, 0) },
        Op::BranchNil { test, empty: false, .. } => (test, NIL | EMPTY | FALSE, NOT_NIL),
        Op::BranchNil { test, empty: true, .. } => (test, EMPTY, NOT_NIL | NOT_NULL),
        Op::BranchCompare { op: Compare::Strict, lhs, rhs, .. } => match facts(known, rhs) {
            f if f & HOLE != 0 => (lhs, HOLE, NOT_HOLE),
            f if f & NIL != 0 => (lhs, NIL | EMPTY | FALSE, NOT_NIL),
            _ => return None,
        },
        _ => return None,
    })
}

/// Whether the test of a branch says yes, when that is known.
fn answer(known: &Known, op: &Op) -> Option<bool> {
    match *op {
        Op::Branch { test, .. } => either(facts(known, test), TRUE, FALSE | EMPTY | HOLE),
        Op::BranchNil { test, empty, .. } => {
            let f = facts(known, test);
            if !empty { return either(f, NIL, NOT_NIL); }
            if f & EMPTY != 0 { Some(true) } else { (f & NOT_NIL != 0 && f & NOT_NULL != 0).then_some(false) }
        }
        _ => compared(known, op),
    }
}

/// When a branch goes to its target.
fn when(op: &Op) -> Option<bool> {
    match op { Op::Branch { when, .. } | Op::BranchNil { when, .. } | Op::BranchCompare { when, .. } => Some(*when), _ => None }
}

/// `known` on the way on which the test of `op` says `yes`.
fn behind(known: &Known, op: &Op, yes: bool, steady: bool) -> Known {
    let mut known = known.clone();
    if let Some((r, holds, not)) = test(&known, op, steady) {
        let f = known.entry(r).or_insert(0);
        *f |= if yes { holds } else { not };
        if *f & INITIALIZER != 0 && *f & NOT_NIL != 0 {
            for f in known.values_mut().filter(|f| **f & INSTANCE != 0) { *f |= NOT_NIL | NOT_NULL; }
        }
    }
    known
}

/// The registers that are tested, and those that values of them are copied from.
fn tested(f: &Function) -> BTreeSet<Reg> {
    let mut out = BTreeSet::new();
    let mut zero = BTreeSet::new();
    for i in &f.code {
        if let Op::Const { dst, value: Const::Num(x) } = i.op { if x == 0.0 { zero.insert(dst); } }
    }
    for i in &f.code {
        match i.op {
            Op::Branch { test, .. } | Op::BranchNil { test, .. } => { out.insert(test); }
            Op::BranchCompare { op: Compare::Strict | Compare::Same, lhs, rhs, .. } | Op::Compare { op: Compare::Strict | Compare::Same, lhs, rhs, .. } =>
                out.extend([lhs, rhs]),
            Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. } if match op {
                Compare::Ge | Compare::Lt => zero.contains(&rhs),
                Compare::Le | Compare::Gt => zero.contains(&lhs),
                _ => false,
            } => out.extend([lhs, rhs]),
            Op::Library { id: Intrinsic::NilToGlobals | Intrinsic::IsInteger | Intrinsic::IsFinite | Intrinsic::IsNan | Intrinsic::IsInfinite, ref args, .. } => out.extend(args),
            _ => {}
        }
    }
    loop {
        let before = out.len();
        for i in &f.code { if let Op::Copy { dst, src } | Op::Increment { dst, src, .. } = i.op { if out.contains(&dst) { out.insert(src); } } }
        if out.len() == before { return out; }
    }
}

/// Write branches that go one way as jumps, or as nothing. None when that takes too long to find out.
fn settle(f: &mut Function, steady: bool) -> Option<bool> {
    let tested = tested(f);
    if tested.is_empty() { return Some(false); }
    let n = f.code.len();
    let flow = Flow::of(f).ok()?;
    let (pads, entered) = (pads(f, &flow), entered(f));
    let mut caught: BTreeMap<usize, BTreeSet<Reg>> = BTreeMap::new();
    for i in &f.code { if let Op::Enter { handler, value, .. } = i.op { caught.entry(handler).or_default().insert(value); } }
    if let Some(h) = f.frame_handler { caught.entry(h.at).or_default().insert(h.value); }
    // Registers start as nil. A parameter can be a hole when the function asks whether it was given.
    let plain = |r: Reg| r >= inputs(f) || r < f.params && (!f.traits.marks_missing || r < f.required);
    let start: Known = tested.iter().filter(|&&r| plain(r)).map(|&r| (r, NOT_HOLE)).collect();
    let mut all = BTreeMap::from([(0, start)]);
    let (mut work, mut fuel) = (BTreeSet::from([0]), 20 * entered.len() + 100);
    while let Some(first) = work.pop_first() {
        fuel = fuel.checked_sub(1)?;
        let mut known = all[&first].clone();
        let mut arrive = |at: usize, known: Known| {
            let changed = match all.get_mut(&at) {
                Some(there) => {
                    let mut changed = false;
                    there.retain(|r, f| {
                        let both = *f & facts(&known, *r);
                        changed |= both != *f;
                        *f = both;
                        both != 0
                    });
                    changed
                }
                None => { all.insert(at, known); true }
            };
            if changed { work.insert(at); }
        };
        let mut pc = first;
        loop {
            let op = &f.code[pc].op;
            for &h in &pads[pc] {
                let mut known = known.clone();
                for r in caught.get(&h).into_iter().flatten() { known.remove(r); }
                arrive(h, known);
            }
            apply(&mut known, op, &tested);
            match (when(op), op.target()) {
                (Some(when), Some(to)) => {
                    let answer = answer(&known, op);
                    if answer != Some(!when) { arrive(to, behind(&known, op, when, steady)); }
                    if answer == Some(when) { break; }
                    known = behind(&known, op, !when, steady);
                }
                (_, Some(to)) => arrive(to, known.clone()),
                _ => {}
            }
            pc += 1;
            if op.ends() || pc >= n { break; }
            if entered.contains(&pc) {
                arrive(pc, known);
                break;
            }
        }
    }
    let mut changed = false;
    for (first, mut known) in all {
        let mut pc = first;
        loop {
            let op = &mut f.code[pc].op;
            if let (Op::Compare { dst, .. } | Op::Library { dst, .. }, Some(yes)) = (&*op, compared(&known, op)) {
                *op = Op::Const { dst: *dst, value: Const::Bool(yes) };
                changed = true;
            }
            if let Op::Library { dst, id: Intrinsic::NilToGlobals, args } = &*op {
                if let &[src] = args.as_slice() {
                    if facts(&known, src) & (NOT_NIL | NOT_NULL) == NOT_NIL | NOT_NULL {
                        *op = Op::Copy { dst: *dst, src };
                        changed = true;
                    }
                }
            }
            apply(&mut known, op, &tested);
            let mut way = None;
            if let (Some(when), Some(to)) = (when(op), op.target()) {
                if let Some(yes) = answer(&known, op) {
                    *op = if yes == when { Op::Jump { to } } else { Op::Nop };
                    changed = true;
                } else {
                    way = Some(behind(&known, op, when, steady));
                    known = behind(&known, op, !when, steady);
                }
            }
            let (ends, target) = (op.ends(), op.target().filter(|&to| to > pc && f.frame_handler.is_none()));
            if let Some(to) = target {
                let on = ahead(f, way.as_ref().unwrap_or(&known), to);
                if on != to {
                    if let Some(target) = f.code[pc].op.target_mut() { *target = on; }
                    changed = true;
                }
            }
            pc += 1;
            if ends || pc >= n || entered.contains(&pc) { break; }
        }
    }
    Some(changed)
}

/// Where control ends up that goes to `to` with `known`, past the tests that it finds first.
fn ahead(f: &Function, known: &Known, mut to: usize) -> usize {
    loop {
        let at = to + f.code[to..].iter().take_while(|i| matches!(i.op, Op::Nop)).count();
        let Some(op) = f.code.get(at).map(|i| &i.op) else { return to };
        let (Some(when), Some(target), Some(yes)) = (when(op), op.target(), answer(known, op)) else { return to };
        let next = if yes == when { target } else { at + 1 };
        // Loops keep the one place where they start.
        if next <= at || next >= f.code.len() { return to; }
        to = next;
    }
}

/// Make tests that only the branch behind them reads a part of it.
fn join(f: &mut Function) -> bool {
    let pairs: Vec<usize> = (1..f.code.len()).filter(|&pc| {
        let Op::Branch { test, .. } = f.code[pc].op else { return false };
        matches!(f.code[pc - 1].op, Op::Truth { dst, .. } | Op::Compare { dst, .. } if dst == test)
    }).collect();
    if pairs.is_empty() { return false; }
    let (ends, entered) = (Ends::of(f), entered(f));
    let mut changed = false;
    for pc in pairs {
        let Op::Branch { test, when, to } = f.code[pc].op else { continue };
        if entered.contains(&pc) || !ends.ends(pc, test) { continue; }
        // The test keeps its place and its handlers, which are those of the branch.
        f.code[pc - 1].op = match f.code[pc - 1].op {
            Op::Truth { src, negate, .. } => Op::Branch { test: src, when: when != negate, to },
            // Whether two are the same is an operation of its own in some outputs.
            Op::Compare { op, lhs, rhs, .. } if op != Compare::Same => Op::BranchCompare { op, lhs, rhs, when, to },
            _ => continue,
        };
        f.code[pc].op = Op::Nop;
        changed = true;
    }
    changed
}

/// Instructions looked at for what made the value of a test.
const MOST_BEFORE: usize = 8;

/// Tests take the place of the jumps to them.
fn repeat(f: &mut Function) -> bool {
    if f.frame_handler.is_some() { return false; }
    let entered = entered(f);
    let test = |pc: usize| {
        let Op::Jump { to } = f.code[pc].op else { return None };
        let at = to + f.code[to..].iter().take_while(|i| matches!(i.op, Op::Nop)).count();
        let i = f.code.get(at).filter(|i| at > pc && at + 1 < f.code.len() && i.rules == f.code[pc].rules)?;
        let (Op::Branch { test, .. } | Op::BranchNil { test, .. }) = i.op else { return None };
        for before in (pc.saturating_sub(MOST_BEFORE)..pc).rev() {
            let (mut made, op) = (false, &f.code[before].op);
            op.visit(&mut |r, written| made |= written && r == test);
            if made { return Some((i.op.clone(), at + 1)); }
            if entered.contains(&(before + 1)) || op.ends() { return None; }
        }
        None
    };
    let mut tests: BTreeMap<usize, (Op, usize)> = (0..f.code.len()).filter_map(|pc| Some((pc, test(pc)?))).collect();
    if tests.is_empty() { return false; }
    super::splice::replace(f, |pc, op, out| match tests.remove(&pc) {
        Some((test, to)) => out.extend([test, Op::Jump { to }]),
        None => out.push(op),
    });
    true
}

fn jumps(f: &mut Function) -> bool {
    // Control that falls into the handler of the whole function is told apart by where it is.
    if f.frame_handler.is_some() { return false; }
    let mut changed = false;
    for pc in 0..f.code.len() {
        let Some(first) = f.code[pc].op.target() else { continue };
        let (mut to, mut seen) = (first, BTreeSet::new());
        while let Op::Jump { to: next } = f.code[to].op {
            // It goes round and round.
            if !seen.insert(to) { to = first; break; }
            to = next;
        }
        if to == first { continue; }
        if let Some(target) = f.code[pc].op.target_mut() { *target = to; }
        changed = true;
    }
    let entered = entered(f);
    for pc in 0..f.code.len() {
        if matches!(f.code[pc].op, Op::Jump { to } if to == pc + 1) {
            f.code[pc].op = Op::Nop;
            changed = true;
            continue;
        }
        if when(&f.code[pc].op).is_none() || f.code[pc].op.target() != Some(pc + 2) || entered.contains(&(pc + 1)) { continue; }
        let Op::Jump { to: other } = f.code[pc + 1].op else { continue };
        if let Op::Branch { when, to, .. } | Op::BranchNil { when, to, .. } | Op::BranchCompare { when, to, .. } = &mut f.code[pc].op {
            (*when, *to) = (!*when, other);
            f.code[pc + 1].op = Op::Nop;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::inline::tests::{checked, looped_main, outcome};
    use crate::ir::{Args, Arith, Builder};

    fn passed(f: Function) -> Module {
        let mut m = checked(vec![f]);
        let before = outcome(&m);
        module(&mut m);
        super::super::verify::module(&m).unwrap();
        assert_eq!(outcome(&m), before, "{m}");
        m
    }

    fn main(body: impl FnOnce(&mut Builder)) -> Module {
        let mut b = Builder::new("main", 0);
        body(&mut b);
        passed(b.finish().unwrap())
    }

    fn branches(m: &Module) -> usize { m.functions[0].code.iter().filter(|i| when(&i.op).is_some()).count() }
    fn jumps_left(m: &Module) -> usize { m.functions[0].code.iter().filter(|i| matches!(i.op, Op::Jump { .. })).count() }

    /// Logs `value` when the hole in `hole` is not in `r`.
    fn unless_hole(b: &mut Builder, r: Reg, hole: Reg) {
        let given = b.label();
        b.constant(hole, Const::Hole);
        b.emit(Op::BranchCompare { op: Compare::Strict, lhs: r, rhs: hole, when: false, to: given });
        b.constant(r, Const::Num(5.0));
        b.bind(given);
        b.set_global("log", r);
    }

    #[test]
    fn a_way_with_a_known_answer_passes_the_next_test() {
        // `x` is the global's truth: where the first test says yes, the second one does too.
        let m = main(|b| {
            let (x, n) = (b.reg(), b.reg());
            let [yes, both, other, end] = [b.label(), b.label(), b.label(), b.label()];
            b.get_global(x, "count");
            b.branch(x, true, yes);
            b.constant(n, Const::Num(1.0));
            b.set_global("log", n);
            b.jump(both);
            b.bind(yes);
            b.constant(n, Const::Num(2.0));
            b.set_global("log", n);
            b.bind(both);
            b.branch(x, false, other);
            b.constant(n, Const::Num(3.0));
            b.set_global("log", n);
            b.jump(end);
            b.bind(other);
            b.constant(n, Const::Num(4.0));
            b.set_global("log", n);
            b.bind(end);
            b.ret(Args::none());
        });
        assert_eq!(branches(&m), 1, "{m}");
    }

    #[test]
    fn a_jump_to_a_test_of_what_it_made_asks_that_itself() {
        // `if (count ? other : 1 < count)`
        let m = main(|b| {
            let (x, n) = (b.reg(), b.reg());
            let [other, test, no] = [b.label(), b.label(), b.label()];
            b.get_global(x, "count");
            b.constant(n, Const::Num(1.0));
            b.branch(x, false, other);
            b.get_global(x, "other");
            b.jump(test);
            b.bind(other);
            b.compare(x, Compare::Lt, n, x);
            b.bind(test);
            b.branch(x, false, no);
            b.set_global("log", n);
            b.bind(no);
            b.ret(Args::none());
        });
        assert_eq!(branches(&m), 3, "{m}");
        let code = &m.functions[0].code;
        assert!(code.iter().any(|i| matches!(i.op, Op::BranchCompare { .. })), "the comparison is a part of its test: {m}");
    }

    #[test]
    fn a_value_that_is_no_hole_is_not_tested_for_one() {
        let m = main(|b| {
            let (x, hole) = (b.reg(), b.reg());
            b.get_global(x, "count");
            unless_hole(b, x, hole);
            b.ret(Args::none());
        });
        assert_eq!(branches(&m), 0, "{m}");
        // What a cell gives without asking can be one, and a hole is one.
        for held in [Const::Hole, Const::Num(2.0)] {
            let m = main(|b| {
                let (x, cell, hole) = (b.reg(), b.reg(), b.reg());
                b.constant(x, held);
                b.emit(Op::NewCell { dst: cell, src: x });
                b.emit(Op::GetCell { dst: x, cell, unset: true });
                unless_hole(b, x, hole);
                b.ret(Args::none());
            });
            assert_eq!(branches(&m), 1, "{m}");
        }
    }

    #[test]
    fn a_comparison_with_a_hole_gives_a_constant_where_the_other_value_is_known() {
        let compares = |held: Const, asks: bool| {
            let m = main(|b| {
                let (x, cell, hole, same) = (b.reg(), b.reg(), b.reg(), b.reg());
                b.constant(x, held);
                b.emit(Op::NewCell { dst: cell, src: x });
                if asks { b.emit(Op::GetCell { dst: x, cell, unset: true }); }
                b.constant(hole, Const::Hole);
                b.emit(Op::Compare { dst: same, op: Compare::Same, lhs: hole, rhs: x });
                for _ in 0..2 {
                    let over = b.label();
                    b.branch(same, true, over);
                    b.set_global("log", same);
                    b.bind(over);
                }
                b.ret(Args::none());
            });
            (m.functions[0].code.iter().filter(|i| matches!(i.op, Op::Compare { .. })).count(), branches(&m))
        };
        assert_eq!([compares(Const::Hole, false), compares(Const::Num(1.0), false), compares(Const::Nil, false)], [(0, 0); 3]);
        assert_eq!(compares(Const::Num(1.0), true).0, 1);
    }

    #[test]
    fn only_a_proven_counter_loses_its_integer_and_sign_checks() {
        let remaining = |start, by, replace| {
            let mut b = Builder::new("loop", 1);
            let (n, copy, zero, whole, sign) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(n, start);
            b.constant(zero, Const::Num(-0.0));
            let head = b.here();
            b.copy(copy, n);
            b.library(whole, Intrinsic::IsInteger, [copy]);
            b.compare(sign, Compare::Ge, copy, zero);
            b.emit(Op::Increment { dst: n, src: n, by });
            if replace { b.copy(n, 0); }
            b.branch(0, true, head);
            b.ret([whole, sign]);
            let mut f = b.finish().unwrap();
            function(&mut f, true);
            (f.code.iter().any(|i| matches!(i.op, Op::Library { .. })), f.code.iter().any(|i| matches!(i.op, Op::Compare { .. })))
        };
        assert_eq!(remaining(Const::Num(0.0), 1, false), (false, false));
        assert_eq!(remaining(Const::Num(f64::MAX), i32::MAX, false), (false, false));
        assert_eq!(remaining(Const::Num(0.5), 1, false), (true, false));
        assert_eq!(remaining(Const::Num(0.0), -1, false), (false, true));
        assert_eq!(remaining(Const::Num(0.0), 1, true), (true, true));
        assert_eq!(remaining(Const::Num(f64::NAN), 1, false), (true, true));
        assert_eq!(remaining(Const::Int32(i32::MAX), 1, false), (true, true));
    }

    #[test]
    fn a_parameter_that_can_be_missing_is_tested_once() {
        for marks in [false, true] {
            let mut b = Builder::new("f", 1);
            b.function().traits.marks_missing = marks;
            b.function().required = 0;
            let hole = b.reg();
            unless_hole(&mut b, 0, hole);
            unless_hole(&mut b, 0, hole);
            b.ret([0]);
            let mut f = b.finish().unwrap();
            function(&mut f, true);
            assert_eq!(f.code.iter().filter(|i| when(&i.op).is_some()).count(), usize::from(marks));
        }
    }

    #[test]
    fn an_instance_is_there_when_its_initializer_is() {
        let kept = |asks: bool, again: bool| {
            let mut b = Builder::new("f", 1);
            let (object, init, this, out) = (b.reg(), b.reg(), b.reg(), b.label());
            b.emit(Op::Instance { dst: object, init, class: 0, asks: false });
            if asks { b.branch_nil(init, true, out); }
            if again { b.emit(Op::Instance { dst: this, init, class: 0, asks: false }); }
            b.library(this, Intrinsic::NilToGlobals, [object]);
            b.set_field(this, "a", 0);
            b.bind(out);
            b.ret([object]);
            let mut f = b.finish().unwrap();
            function(&mut f, true);
            f.code.iter().any(|i| matches!(i.op, Op::Library { .. }))
        };
        assert_eq!([kept(true, false), kept(true, true), kept(false, false)], [false, false, true]);
        // Another one takes the place of the initializer before the test.
        let mut b = Builder::new("f", 1);
        let (object, init, other, out) = (b.reg(), b.reg(), b.reg(), b.label());
        b.emit(Op::Instance { dst: object, init, class: 0, asks: false });
        b.emit(Op::Instance { dst: other, init, class: 0, asks: false });
        b.branch_nil(init, true, out);
        b.library(other, Intrinsic::NilToGlobals, [object]);
        b.set_field(other, "a", 0);
        b.bind(out);
        b.ret([object]);
        let mut f = b.finish().unwrap();
        function(&mut f, true);
        assert!(f.code.iter().any(|i| matches!(i.op, Op::Library { .. })));
    }

    #[test]
    fn a_test_that_was_made_is_not_made_again() {
        let twice = |second: &dyn Fn(&mut Builder, Reg, usize), between: bool| {
            let m = main(|b| {
                let (x, y, out) = (b.reg(), b.reg(), b.label());
                b.get_global(x, "count");
                b.copy(y, x);
                b.branch(x, false, out);
                if between { b.get_global(x, "count"); }
                second(b, x, out);
                b.set_global("log", x);
                b.bind(out);
                b.ret([y]);
            });
            branches(&m)
        };
        let truth: &dyn Fn(&mut Builder, Reg, usize) = &|b, x, out| b.branch(x, false, out);
        let nil: &dyn Fn(&mut Builder, Reg, usize) = &|b, x, out| b.emit(Op::BranchNil { test: x, when: true, empty: true, to: out });
        assert_eq!([twice(truth, false), twice(nil, false)], [1, 1]);
        // It holds something else by then.
        assert_eq!([twice(truth, true), twice(nil, true)], [2, 2]);
    }

    #[test]
    fn where_ways_meet_both_have_to_know() {
        let both = |known: bool| branches(&main(|b| {
            let (x, test, other, end) = (b.reg(), b.reg(), b.label(), b.label());
            b.get_global(test, "count");
            b.branch(test, false, other);
            b.constant(x, Const::Num(1.0));
            b.jump(end);
            b.bind(other);
            if known { b.constant(x, Const::Num(2.0)); } else { b.get_global(x, "count"); }
            b.bind(end);
            let out = b.label();
            b.branch_nil(x, true, out);
            b.set_global("log", x);
            b.bind(out);
            b.ret(Args::none());
        }));
        assert_eq!([both(true), both(false)], [1, 2]);
    }

    #[test]
    fn a_loop_can_take_away_what_held_before_it() {
        let m = passed(looped_main(|b| {
            let x = b.reg();
            b.constant(x, Const::Num(1.0));
        }, |b, _| {
            let out = b.label();
            b.branch_nil(0, true, out);
            b.set_global("log", 0);
            b.bind(out);
            b.constant(0, Const::Nil);
        }, |b| b.ret([0])));
        assert_eq!(branches(&m), 2, "{m}");
    }

    #[test]
    fn a_handler_knows_only_what_held_all_along() {
        let m = main(|b| {
            let (x, error, handler, out) = (b.reg(), b.reg(), b.label(), b.label());
            b.constant(x, Const::Num(1.0));
            b.enter(handler, error);
            b.set_global("log", x);
            b.constant(x, Const::Nil);
            b.emit(Op::Throw { value: x, keeps_frames: false });
            b.bind(handler);
            b.branch_nil(x, true, out);
            b.set_global("log", x);
            b.bind(out);
            b.ret(Args::none());
        });
        assert_eq!(branches(&m), 1, "{m}");
    }

    #[test]
    fn truth_that_can_change_is_asked_again() {
        let mut b = Builder::new("f", 1);
        let out = b.label();
        for _ in 0..2 { b.branch(0, false, out); }
        b.emit(Op::BranchNil { test: 0, when: true, empty: true, to: out });
        b.set_global("log", 0);
        b.bind(out);
        b.ret([0]);
        let f = b.finish().unwrap();
        for (steady, left) in [(true, 1), (false, 2)] {
            let mut f = f.clone();
            function(&mut f, steady);
            assert_eq!(f.code.iter().filter(|i| when(&i.op).is_some()).count(), left);
        }
    }

    #[test]
    fn a_test_becomes_part_of_the_branch_that_alone_reads_it() {
        for read in [false, true] {
            let m = main(|b| {
                let (x, t, two, out) = (b.reg(), b.reg(), b.reg(), b.label());
                b.get_global(x, "count");
                b.constant(two, Const::Num(2.0));
                b.compare(t, Compare::Lt, x, two);
                b.branch(t, false, out);
                b.set_global("log", x);
                b.bind(out);
                b.ret([if read { t } else { x }]);
            });
            assert_eq!(m.functions[0].code.iter().any(|i| matches!(i.op, Op::Compare { .. })), read, "{m}");
        }
        // Turned around, and the same way.
        for negate in [false, true] {
            let mut b = Builder::new("f", 1);
            let (t, out) = (b.reg(), b.label());
            b.emit(Op::Truth { dst: t, src: 0, negate });
            b.branch(t, true, out);
            b.set_global("log", 0);
            b.bind(out);
            b.ret([0]);
            let mut f = b.finish().unwrap();
            assert!(join(&mut f));
            assert!(matches!(f.code[0].op, Op::Branch { test: 0, when, .. } if when != negate));
        }
    }

    #[test]
    fn jumps_go_where_they_lead_and_no_further() {
        let m = main(|b| {
            let (x, a, c, end) = (b.reg(), b.label(), b.label(), b.label());
            b.get_global(x, "count");
            b.branch(x, true, a);
            b.jump(c);
            b.bind(a);
            b.set_global("log", x);
            b.jump(end);
            b.bind(c);
            b.jump(end);
            b.bind(end);
            b.binary(x, Arith::Add, x, x);
            b.ret([x]);
        });
        assert_eq!((branches(&m), jumps_left(&m)), (1, 0), "{m}");
        // One that never ends.
        let mut b = Builder::new("f", 1);
        let (a, c) = (b.label(), b.label());
        b.branch(0, true, a);
        b.ret([0]);
        b.bind(a);
        b.jump(c);
        b.bind(c);
        b.jump(a);
        let mut f = b.finish().unwrap();
        function(&mut f, true);
        assert!(f.code.iter().any(|i| matches!(i.op, Op::Jump { .. })));
        Flow::of(&f).unwrap();
    }
}
