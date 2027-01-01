//! What the uses of an element say about it. An element that is taken for a number and is none leaves the typed
//! body, and one that lives across the head of a loop keeps every turn out of it. So all uses that the read reaches
//! count, however far away: one that only makes sense for something else decides.
use super::super::super::twin::Kind;
use super::expected::number;
use super::native;
use crate::aot_abi::dynamic::Rules;
use crate::ir::{self, successors, Arith, Compare, Const, Op, Operand, Reg};
use std::collections::BTreeSet;

/// How many instructions behind a read are searched for its uses.
const REACH: usize = 1024;

/// How far before a use the constant beside it is searched.
const NEAR: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    /// Made for numbers.
    Number,
    /// Made for something else, or asks whether it is there at all.
    Other,
    /// Passed on, which anything can be.
    Open,
}

/// Whether the element that the instruction at `pc` reads into `dst` is better read whatever it holds. This is a
/// choice of cost only: both ways check what is there.
pub(super) fn tagged(f: &ir::Function, pc: usize, dst: Reg, rules: Rules, expected: bool) -> bool {
    let mut numeric = false;
    let mut seen = BTreeSet::new();
    let mut work: Vec<(usize, Reg)> = successors(pc, &f.code[pc].op).map(|at| (at, dst)).collect();
    while let Some((at, r)) = work.pop() {
        if seen.len() >= REACH { break; }
        let Some(i) = f.code.get(at) else { continue };
        if !seen.insert((at, r)) { continue; }
        match role(f, at, r, rules) {
            Use::Number => numeric = true,
            Use::Other => return true,
            // Equality against a nonconstant operand says nothing on its
            // own. Keep independent evidence from numeric storage or the
            // type of the other operand, even across a copy. An object use
            // on another path still wins.
            Use::Open if expected && matches!(i.op,
                Op::Compare { lhs, rhs, .. } | Op::BranchCompare { lhs, rhs, .. } if lhs == r || rhs == r) => numeric = true,
            Use::Open => {}
        }
        if let Op::Copy { dst, src } = i.op {
            if src == r && dst != r { work.extend(successors(at, &i.op).map(|to| (to, dst))); }
        }
        let mut written = false;
        i.op.visit(&mut |x, write| written |= write && x == r);
        if !written { work.extend(successors(at, &i.op).map(|to| (to, r))); }
    }
    !numeric
}

/// Whether what the instruction at `pc` leaves in `dst` is used as an object next, whatever else happens. The test for
/// nothing before that, which fails there, belongs to such a use.
pub(super) fn as_object(f: &ir::Function, pc: usize, dst: Reg) -> bool {
    let (mut at, mut r) = (pc + 1, dst);
    for _ in 0..NEAR {
        let Some(i) = f.code.get(at) else { return false };
        match i.op {
            Op::GetField { on, .. } | Op::SetField { on, .. } | Op::Method { on, .. } | Op::GetIndex { on, .. } | Op::SetIndex { on, .. }
            | Op::Length { src: on, .. } | Op::StepsPlainly { src: on, .. } | Op::Attempt { on, .. } | Op::HasAccessor { on, .. }
            | Op::FindAccessor { on, .. } if on == r => return true,
            Op::BranchNil { test, when: false, to, .. } if test == r && matches!(f.code.get(at + 1), Some(ir::Inst { op: Op::Fail { .. }, .. })) => {
                at = to;
                continue;
            }
            Op::Copy { dst, src } if src == r => r = dst,
            _ => {
                let mut touches = false;
                i.op.visit(&mut |x, _| touches |= x == r);
                if touches || i.op.ends() || i.op.target().is_some() { return false; }
            }
        }
        at += 1;
    }
    false
}

/// Whether one of the instructions at `sites` leads to another one, or to itself, while `r` stays what it is.
pub(super) fn again(f: &ir::Function, sites: &BTreeSet<usize>, r: Reg) -> bool {
    let mut seen = BTreeSet::new();
    let mut work: Vec<usize> = sites.iter().copied().collect();
    while let Some(pc) = work.pop() {
        let Some(i) = f.code.get(pc) else { continue };
        let mut written = false;
        i.op.visit(&mut |x, write| written |= write && x == r);
        if written { continue; }
        for to in successors(pc, &i.op) {
            if sites.contains(&to) || seen.len() == REACH { return true; }
            if seen.insert(to) { work.push(to); }
        }
    }
    false
}

/// The constant that a register holds before the instruction at `pc`, as far as one can see nearby.
pub(super) fn beside(f: &ir::Function, pc: usize, r: Reg) -> Option<&Const> {
    for i in f.code[..pc].iter().rev().take(NEAR) {
        if let Op::Const { dst, value } = &i.op {
            if *dst == r { return Some(value); }
        }
        let mut written = false;
        i.op.visit(&mut |x, write| written |= write && x == r);
        if written || i.op.ends() { return None; }
    }
    None
}

/// What the instruction at `pc` says about the register `r`, which it may not use at all.
fn role(f: &ir::Function, pc: usize, r: Reg, rules: Rules) -> Use {
    let decide = |other: bool, numeric: bool| if other { Use::Other } else if numeric { Use::Number } else { Use::Open };
    let against = |value: Option<&Const>, unknown: Use| match value {
        Some(value) if number(value) => Use::Number,
        Some(_) => Use::Other,
        None => unknown,
    };
    match &f.code[pc].op {
        Op::Binary { op, lhs, rhs, .. } => {
            let right = matches!(rhs, Operand::Reg(x) if *x == r);
            if *lhs != r && !right { return Use::Open; }
            if *op != Arith::Add { return Use::Number; }
            // A sum with a text is a text.
            against(match rhs {
                Operand::Const(value) => Some(value),
                Operand::Reg(x) => beside(f, pc, if right { *lhs } else { *x }),
            }, Use::Number)
        }
        Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. } => {
            if *lhs != r && *rhs != r { return Use::Open; }
            if !matches!(op, Compare::Eq | Compare::Ne | Compare::Strict | Compare::Same) { return Use::Number; }
            against(beside(f, pc, if *lhs == r { *rhs } else { *lhs }), Use::Open)
        }
        Op::Negate { src, .. } | Op::Invert { src, .. } | Op::Increment { src, .. } | Op::Convert { src, .. } => decide(false, *src == r),
        Op::ForPrep { at, .. } | Op::ForLoop { at, .. } => decide(false, (*at..*at + 3).contains(&r)),
        Op::Library { id, args, .. } => {
            let computes = !native::asks(*id) && native::computed(*id, rules, &vec![Kind::Num; args.len()]).is_some();
            decide(false, computes && args.contains(&r))
        }
        Op::GetIndex { on, key, .. } => decide(*on == r, *key == r),
        Op::SetIndex { on, key, src } => decide(*on == r, *key == r || *src == r),
        Op::GetField { on, .. } | Op::SetField { on, .. } | Op::DefineField { on, .. } | Op::Define { on, .. } | Op::Accessor { on, .. }
        | Op::GetHostField { on, .. } | Op::GetPrivate { on, .. } | Op::SetPrivate { on, .. } | Op::Method { on, .. } | Op::Delete { on, .. }
        | Op::Contains { on, .. } | Op::GetSlice { on, .. } | Op::SetSlice { on, .. } | Op::SetRun { on, .. } | Op::Append { to: on, .. }
        | Op::NewCopy { from: on, .. } | Op::Length { src: on, .. } | Op::Iterate { src: on, .. } | Op::Unpack { src: on, .. }
        | Op::IsClosure { src: on, .. } | Op::StepsPlainly { src: on, .. } | Op::RunsBound { src: on, .. } | Op::CaptureOf { closure: on, .. } | Op::GetCell { cell: on, .. } | Op::SetCell { cell: on, .. }
        | Op::Construct { class: on, .. } | Op::Truth { src: on, .. } | Op::Branch { test: on, .. } | Op::BranchNil { test: on, .. } => decide(*on == r, false),
        Op::Extend { to, from } => decide(*to == r || *from == r, false),
        Op::RunsNative { callee, on, .. } => decide(*callee == r || *on == Some(r), false),
        Op::Attempt { on, callee, .. } => decide(*on == r || *callee == Some(r), false),
        Op::Call { callee, receiver, .. } | Op::TailCall { callee, receiver, .. } => decide(*callee == r || *receiver == Some(r), false),
        _ => Use::Open,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Builder;

    /// Whether the element read by the first instruction is read whatever it holds, for the uses that `f` makes.
    fn of(f: impl FnOnce(&mut Builder, Reg)) -> bool {
        let mut b = Builder::new("f", 3);
        let x = b.reg();
        b.emit(Op::GetIndex { dst: x, on: 0, key: 1 });
        f(&mut b, x);
        tagged(&b.finish().unwrap(), 0, x, Rules::DOUBLE_NUMBERS, false)
    }

    fn sum(b: &mut Builder, x: Reg) { b.emit(Op::Binary { dst: 2, op: Arith::Add, lhs: 2, rhs: Operand::Reg(x), in_place: false }); }

    #[test]
    fn compared_elements_use_numeric_evidence_unless_a_path_requires_an_object() {
        for object in [false, true] {
            let mut b = Builder::new("compare", 3);
            let (x, y, out) = (b.reg(), b.reg(), b.label());
            b.emit(Op::GetIndex { dst: x, on: 0, key: 1 });
            b.copy(y, x);
            b.emit(Op::BranchCompare { op: Compare::Strict, lhs: 2, rhs: y, when: false, to: out });
            if object { b.get_field(2, y, "field"); }
            b.bind(out);
            b.ret([2]);
            let f = b.finish().unwrap();
            assert!(tagged(&f, 0, x, Rules::DOUBLE_NUMBERS, false));
            assert_eq!(tagged(&f, 0, x, Rules::DOUBLE_NUMBERS, true), object);
        }
    }

    #[test]
    fn a_far_use_as_an_object_decides() {
        assert!(!of(|b, x| { sum(b, x); b.ret([2]); }));
        // Behind more than the instructions nearby, also where it counts as a number before that.
        assert!(of(|b, x| {
            sum(b, x);
            let t = b.reg();
            for _ in 0..100 { b.constant(t, Const::Num(1.0)); }
            b.get_field(t, x, "kind");
            b.ret([t]);
        }));
        // Around a loop and through a copy.
        assert!(of(|b, x| {
            let (t, y) = (b.reg(), b.reg());
            b.copy(y, x);
            let (head, out) = (b.here(), b.label());
            b.branch(2, true, out);
            sum(b, x);
            b.get_field(t, y, "x");
            b.jump(head);
            b.bind(out);
            b.ret([2]);
        }));
    }

    #[test]
    fn a_register_that_gets_another_value_says_nothing_more() {
        assert!(!of(|b, x| {
            sum(b, x);
            b.emit(Op::GetCapture { dst: x, index: 0 });
            b.get_field(2, x, "kind");
            b.ret([2]);
        }));
    }

    #[test]
    fn a_use_as_an_object_is_seen_behind_a_test_for_nothing() {
        let of = |f: &dyn Fn(&mut Builder, Reg)| {
            let mut b = Builder::new("f", 3);
            let x = b.reg();
            b.emit(Op::GetIndex { dst: x, on: 0, key: 1 });
            f(&mut b, x);
            as_object(&b.finish().unwrap(), 0, x)
        };
        assert!(of(&|b, x| { b.get_field(2, x, "kind"); b.ret([2]); }));
        assert!(of(&|b, x| {
            let (there, y) = (b.label(), b.reg());
            b.branch_nil(x, false, there);
            b.fail(1);
            b.bind(there);
            b.copy(y, x);
            b.get_field(2, y, "kind");
            b.ret([2]);
        }));
        // Another value, another use first, or a way around it.
        assert!(!of(&|b, x| { b.constant(x, Const::Nil); b.get_field(2, x, "kind"); b.ret([2]); }));
        assert!(!of(&|b, x| { sum(b, x); b.get_field(2, x, "kind"); b.ret([2]); }));
        assert!(!of(&|b, x| { let out = b.label(); b.branch(2, true, out); b.get_field(2, x, "kind"); b.bind(out); b.ret([2]); }));
    }

    #[test]
    fn a_read_comes_again_in_a_loop_and_behind_another_one() {
        let of = |second: bool, looping: bool, writes: bool| {
            let mut b = Builder::new("f", 3);
            let (head, out) = (b.here(), b.label());
            b.branch(2, true, out);
            b.get_field(1, 0, "a");
            if writes { b.constant(0, Const::Nil); }
            if second { b.get_field(1, 0, "b"); }
            if looping { b.jump(head); }
            b.bind(out);
            b.ret([1]);
            let f = b.finish().unwrap();
            let sites = f.code.iter().enumerate().filter(|(_, i)| matches!(i.op, Op::GetField { .. })).map(|(pc, _)| pc).collect();
            again(&f, &sites, 0)
        };
        assert!(!of(false, false, false));
        assert!(of(true, false, false) && of(false, true, false));
        assert!(!of(true, false, true) && !of(false, true, true));
    }

    #[test]
    fn what_is_only_passed_on_can_be_anything() {
        assert!(of(|b, x| b.ret([x])));
        assert!(of(|b, x| { b.call(2, 2, [x]); b.ret([2]); }));
        assert!(!of(|b, x| { b.emit(Op::SetIndex { on: 0, key: 1, src: x }); b.ret([2]); }));
        assert!(!of(|b, x| { b.emit(Op::GetIndex { dst: 2, on: 0, key: x }); b.ret([2]); }));
    }

    #[test]
    fn constants_beside_it_tell_texts_from_numbers() {
        let compared = |to: Const| of(move |b, x| {
            let t = b.reg();
            b.constant(t, to);
            b.emit(Op::Compare { dst: 2, op: Compare::Strict, lhs: x, rhs: t });
            b.ret([2]);
        });
        assert!(compared(Const::text("a")));
        assert!(!compared(Const::Num(1.0)));
        let added = |to: Const| of(move |b, x| {
            b.emit(Op::Binary { dst: 2, op: Arith::Add, lhs: x, rhs: Operand::Const(to), in_place: false });
            b.ret([2]);
        });
        assert!(added(Const::text("a")));
        assert!(!added(Const::Num(1.0)));
    }
}
