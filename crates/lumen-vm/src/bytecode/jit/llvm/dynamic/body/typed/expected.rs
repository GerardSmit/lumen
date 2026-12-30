//! Which results of unknown type a function only uses as numbers. The typed body expects a number there: it
//! checks the result once, keeps it in a register, and leaves for the general body at the next instruction
//! when it is something else. So this only decides what is worth it, never what is right.
use super::super::super::twin::Kind;
use super::native;
use crate::aot_abi::dynamic::Rules;
use crate::ir::{self, Arith, Compare, Const, Intrinsic, Op, Operand, Reg, Results};
use std::collections::BTreeSet;

/// How many instructions after a result are searched for its uses.
const NEAR: usize = 48;

pub(super) fn number(value: &Const) -> bool { matches!(value, Const::Num(_) | Const::Int(_)) }

/// The register a read of unknown type or a call leaves its result in.
pub(in super::super::super) fn result(op: &Op) -> Option<Reg> {
    match op {
        Op::GetField { dst, called: false, .. } | Op::GetIndex { dst, .. } | Op::GetCell { dst, .. } | Op::GetCapturedCell { dst, .. } | Op::GetStatic { dst, .. }
        | Op::GetCapture { dst, .. } | Op::CaptureOf { dst, .. } | Op::GetGlobal { dst, .. } | Op::Library { dst, .. } | Op::Length { dst, .. }
        | Op::Call { results: Results::To { first: dst, count: 1 }, .. }
        | Op::Attempt { dst, id: Intrinsic::ListPush | Intrinsic::ListPop | Intrinsic::TextUnitAt | Intrinsic::TextCodePointAt
            | Intrinsic::TextFind | Intrinsic::TextFindLast | Intrinsic::TextCollate | Intrinsic::MapGet, .. } => Some(*dst),
        _ => None,
    }
}

/// The instructions whose result is expected to be a number.
pub(super) fn numbers(f: &ir::Function, rules: Rules) -> BTreeSet<usize> {
    let used = Used::of(f, rules);
    f.code.iter().enumerate().filter(|(pc, i)| result(&i.op).is_some_and(|dst| used.as_number(f, pc + 1, dst))).map(|(pc, _)| pc).collect()
}

/// What tells how registers are used.
pub(super) struct Used { numeric: Vec<bool>, rules: Rules }

impl Used {
    pub fn of(f: &ir::Function, rules: Rules) -> Self { Self { numeric: numeric(f), rules } }

    /// Whether what the register holds before the instruction at `pc` is used as a number soon.
    pub fn as_number(&self, f: &ir::Function, pc: usize, r: Reg) -> bool { wanted(f, pc, r, &self.numeric, self.rules) }
}

/// The registers that are set to numbers, and to nothing known to be something else.
fn numeric(f: &ir::Function) -> Vec<bool> {
    let (mut numeric, mut other) = (vec![false; f.regs], vec![false; f.regs]);
    for i in &f.code {
        match &i.op {
            Op::Const { dst, value } if number(value) => numeric[*dst] = true,
            Op::Const { dst, value } => other[*dst] |= !matches!(value, Const::Nil | Const::Hole),
            Op::Binary { dst, op, .. } if *op != Arith::Add => numeric[*dst] = true,
            Op::Increment { dst, .. } | Op::Negate { dst, .. } | Op::Convert { dst, .. } => numeric[*dst] = true,
            Op::Concat { dst, .. } | Op::Format { dst, .. } | Op::New { dst, .. } => other[*dst] = true,
            _ => {}
        }
    }
    numeric.into_iter().zip(other).map(|(n, o)| n && !o).collect()
}

/// Whether the register holds a number before the instruction at `pc`, as far as one can see nearby.
fn holds(f: &ir::Function, pc: usize, r: Reg, numeric: &[bool]) -> bool {
    for i in f.code[..pc].iter().rev().take(NEAR) {
        match &i.op {
            Op::Const { dst, value } if *dst == r => return number(value),
            Op::Binary { dst, op, .. } if *dst == r && *op != Arith::Add => return true,
            Op::Increment { dst, .. } | Op::Negate { dst, .. } if *dst == r => return true,
            op => {
                let mut writes = false;
                op.visit(&mut |x, written| writes |= written && x == r);
                if writes || op.ends() { break; }
            }
        }
    }
    numeric[r]
}

fn wanted(f: &ir::Function, start: usize, dst: Reg, numeric: &[bool], rules: Rules) -> bool {
    // Every register that holds the value, or a sum with it: what is a number then makes it one too.
    let mut same = BTreeSet::from([dst]);
    // Those of them that are a sum. What is added up before it names an element is a position.
    let mut sums = BTreeSet::new();
    let mut next = start;
    for _ in 0..NEAR {
        let pc = next;
        let Some(i) = f.code.get(pc) else { return false };
        next += 1;
        // Behind an attempt lies the call it makes unnecessary.
        if let Op::Jump { to } = i.op {
            if to <= pc { return false; }
            next = to;
            continue;
        }
        let has = |r: &Reg| same.contains(r);
        match &i.op {
            Op::Copy { dst, src } => {
                let sum = sums.contains(src);
                if has(src) { same.insert(*dst); } else { same.remove(dst); }
                if sum { sums.insert(*dst); } else { sums.remove(dst); }
                if same.is_empty() { return false; }
                continue;
            }
            Op::Binary { dst, op, lhs, rhs, .. } => {
                let right = match rhs { Operand::Reg(r) => has(r), Operand::Const(_) => false };
                if has(lhs) || right {
                    if *op != Arith::Add { return true; }
                    let beside = match rhs {
                        Operand::Const(value) => number(value),
                        Operand::Reg(r) if has(lhs) => !has(r) && holds(f, pc, *r, numeric),
                        Operand::Reg(_) => holds(f, pc, *lhs, numeric),
                    };
                    if beside { return true; }
                    if matches!(rhs, Operand::Const(_)) { return false; }
                    let other = match rhs { Operand::Reg(r) if has(lhs) => *r, _ => *lhs };
                    if super::used::beside(f, pc, other).is_some_and(|c| !number(c)) { return false; }
                    same.insert(*dst);
                    sums.insert(*dst);
                    continue;
                }
            }
            Op::Increment { src, .. } | Op::Negate { src, .. } | Op::Invert { src, .. } if has(src) => return true,
            Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. } if has(lhs) || has(rhs) => {
                let beside = if has(lhs) { *rhs } else { *lhs };
                // Anything can be the same as something or not: a text, nil.
                let same = matches!(op, Compare::Eq | Compare::Ne | Compare::Strict | Compare::Same);
                if !same || holds(f, pc, beside, numeric) { return true; }
                return false;
            }
            Op::Library { id, args, .. } if args.iter().any(has) => {
                return !native::asks(*id) && !matches!(id, Intrinsic::NumberOf | Intrinsic::ToNumber)
                    && native::computed(*id, rules, &vec![Kind::Num; args.len()]).is_some();
            }
            _ => {}
        }
        let key = match &i.op {
            Op::GetIndex { on, key, .. } if !has(on) => Some(key),
            Op::SetIndex { on, key, src } if !has(on) && !has(src) => Some(key),
            _ => None,
        }.filter(|key| has(key));
        if key.is_some_and(|key| sums.contains(key)) { return true; }
        let (mut used, mut written) = (false, Vec::new());
        i.op.visit(&mut |r, write| if write { written.push(r); } else { used |= same.contains(&r); });
        // The name of an element can be anything.
        if used && key.is_none() || i.op.ends() { return false; }
        for r in written { same.remove(&r); sums.remove(&r); }
        if same.is_empty() { return false; }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Builder;

    fn read(b: &mut Builder, dst: Reg, name: &str) { b.emit(Op::GetField { dst, on: 0, name: Const::text(name), called: false }); }

    #[test]
    fn the_result_of_an_attempt_is_followed_past_the_call() {
        let mut b = Builder::new("f", 2);
        let (made, v, callee, sum) = (b.reg(), b.reg(), b.reg(), b.reg());
        let (other, end) = (b.label(), b.label());
        b.constant(sum, Const::Num(0.0));
        let kinds = ir::Kinds::of(&[crate::aot_abi::dynamic::ON_LIST]);
        b.emit(Op::Attempt { dst: made, id: Intrinsic::ListPop, on: 0, kinds, callee: None, args: vec![], other });
        b.copy(v, made);
        b.jump(end);
        b.bind(other);
        b.emit(Op::GetField { dst: callee, on: 0, name: Const::text("pop"), called: true });
        b.emit(Op::Call { callee, receiver: Some(0), args: ir::Args::none(), results: Results::one(v) });
        b.bind(end);
        b.emit(Op::Binary { dst: sum, op: Arith::Sub, lhs: sum, rhs: v.into(), in_place: false });
        b.ret([sum]);
        let f = b.finish().unwrap();
        assert_eq!(numbers(&f, Rules::DOUBLE_NUMBERS), BTreeSet::from([1, 5]));
    }

    #[test]
    fn only_what_is_used_as_a_number_is_expected_to_be_one() {
        let of = |code: &dyn Fn(&mut Builder)| {
            let mut b = Builder::new("f", 3);
            code(&mut b);
            let f = b.finish().unwrap();
            numbers(&f, Rules::DOUBLE_NUMBERS)
        };
        // A sum names an element by its position, and a value by itself can be a name.
        let at = |sum: bool, text: bool| of(&move |b: &mut Builder| {
            let (x, y) = (b.reg(), b.reg());
            read(b, x, "x");
            if text { b.constant(y, Const::text("a")); } else { b.copy(y, 1); }
            if sum { b.binary(x, Arith::Add, x, y); }
            b.emit(Op::GetIndex { dst: x, on: 2, key: x });
            b.ret([x]);
        });
        assert_eq!(at(true, false), BTreeSet::from([0]));
        assert!(at(true, true).is_empty() && at(false, false).is_empty());
        // A sum tells nothing by itself, a product of it does.
        let sum = |b: &mut Builder| { let (x, y) = (b.reg(), b.reg()); read(b, x, "x"); read(b, y, "y"); b.binary(x, Arith::Add, x, y); x };
        assert!(of(&|b| { let x = sum(b); b.ret([x]); }).is_empty());
        assert_eq!(of(&|b| { let x = sum(b); b.binary(x, Arith::Mul, x, x); b.ret([x]); }), BTreeSet::from([0, 1]));
        // Passed on, stored or tested it can be anything.
        assert!(of(&|b| { let x = b.reg(); read(b, x, "x"); b.call(x, 1, [x]); b.ret([x]); }).is_empty());
        assert!(of(&|b| { let x = b.reg(); read(b, x, "x"); b.emit(Op::SetField { on: 1, name: Const::text("y"), src: x }); b.ret([x]); }).is_empty());
        // Compared with a text or nil it is no number, compared with a number it is.
        let compared = |op: Compare, to: Const| of(&move |b: &mut Builder| {
            let (x, y) = (b.reg(), b.reg());
            read(b, x, "x");
            b.constant(y, to.clone());
            b.emit(Op::Compare { dst: x, op, lhs: x, rhs: y });
            b.ret([x]);
        });
        for op in [Compare::Eq, Compare::Ne, Compare::Strict, Compare::Same] {
            for to in [Const::text("a"), Const::Nil] { assert!(compared(op, to).is_empty(), "{op:?}"); }
            assert_eq!(compared(op, Const::Num(1.0)), BTreeSet::from([0]), "{op:?}");
        }
        assert_eq!(compared(Compare::Lt, Const::Nil), BTreeSet::from([0]));
        // Added to an accumulator that starts as a number, or as a text.
        let accumulated = |start: Const| of(&move |b: &mut Builder| {
            let (s, x) = (b.reg(), b.reg());
            b.constant(s, start.clone());
            read(b, x, "x");
            b.binary(s, Arith::Add, s, x);
            b.ret([s]);
        });
        assert_eq!(accumulated(Const::Num(0.0)), BTreeSet::from([1]));
        assert!(accumulated(Const::text("")).is_empty());
        // The value is gone before the use.
        assert!(of(&|b| { let x = b.reg(); read(b, x, "x"); b.constant(x, Const::Num(2.0)); b.binary(x, Arith::Mul, x, x); b.ret([x]); }).is_empty());
    }
}
