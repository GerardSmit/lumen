//! One text for a chain of additions.
//!
//! `a + "/" + b + "/" + c` makes a text for each `+`, of which only the last one stays. Where the types say that
//! all operands are texts and numbers and that each addition joins them, the additions before the last one only
//! keep their right operand, and the last one is an [`Op::Concat`] of all of them. Neither runs code of the
//! program. What makes an operand can do anything meanwhile, also with branches, as long as control that passes the
//! first addition comes to the last one or leaves the function.
use super::infer::Types;
use super::live::Ends;
use super::{Arith, Const, Function, Module, Op, Operand, Reg, Rules, Type};
use crate::aot_abi::dynamic as abi;
use std::collections::BTreeSet;

/// The operands that the runtime joins at once.
const MOST_PARTS: usize = 8;
/// Instructions looked at between two additions.
const MOST_BETWEEN: usize = 64;

/// The additions of a chain, in order, and the left operand of the first one.
pub(super) struct Chain {
    first: Reg,
    adds: Vec<usize>,
}

/// Whether the function may have chains.
pub(super) fn hinted(m: &Module, f: &Function) -> bool {
    if m.library.hooks.iter().any(|(h, _)| matches!(h, abi::Hook::Add | abi::Hook::ReflectedAdd | abi::Hook::Concat)) { return false; }
    let adds = f.code.iter().enumerate().filter(|(pc, i)| matches!(i.op, Op::Binary { op: Arith::Add, .. }) && joining(m.rules_at(f, *pc)));
    adds.take(2).count() == 2 && f.code.iter().any(|i| matches!(i.op, Op::Const { value: Const::Text(_), .. } | Op::Concat { .. } | Op::Format { .. }))
}

fn joining(rules: Rules) -> bool { rules.has(Rules::ADD_TEXT) && rules.has(Rules::ADD_FORMATS) }

pub(super) fn find(m: &Module, f: &Function, types: &Types, ends: &Ends) -> Vec<Chain> {
    if !hinted(m, f) { return vec![]; }
    let shown = |t: Type| matches!(t, Type::Text | Type::Num | Type::Int | Type::Int32 | Type::Float32);
    // The result and the operands of an addition that joins texts.
    let join = |pc: usize| {
        let Op::Binary { dst, op: Arith::Add, lhs, ref rhs, .. } = f.code[pc].op else { return None };
        let left = types.get(pc, lhs);
        let right = match rhs {
            Operand::Reg(r) => types.get(pc, *r),
            Operand::Const(Const::Num(_)) => Type::Num,
            Operand::Const(Const::Int(_)) => Type::Int,
            Operand::Const(_) => return None,
        };
        let fits = joining(m.rules_at(f, pc)) && shown(left) && shown(right) && (left == Type::Text || right == Type::Text);
        fits.then_some((dst, lhs, rhs))
    };
    let mut handlers: Vec<usize> = f.frame_handler.iter().map(|h| h.at).collect();
    let mut jumps: Vec<(usize, usize)> = vec![];
    for (pc, i) in f.code.iter().enumerate() {
        jumps.extend(i.op.target().map(|to| (pc, to)));
        if let Op::Enter { handler, .. } = i.op { handlers.push(handler); }
    }
    // Control passes both or neither, and nobody else sees what the first one gave.
    let paired = |a: usize, b: usize, r: Reg, dst: Reg| {
        let inside = |pc: usize| a < pc && pc < b;
        let comes = |pc: usize| a < pc && pc <= b;
        (dst == r || ends.ends(b, r)) && handlers.iter().all(|&h| !comes(h) && ends.free_at(h, r))
            && jumps.iter().all(|&(from, to)| inside(from) == comes(to))
    };
    let next = |a: usize, r: Reg| {
        for pc in (a + 1..f.code.len()).take(MOST_BETWEEN) {
            if let Some((dst, lhs, rhs)) = join(pc) {
                if lhs == r { return (*rhs != Operand::Reg(r) && paired(a, pc, r, dst)).then_some(pc); }
            }
            let mut touched = false;
            f.code[pc].op.visit(&mut |x, _| touched |= x == r);
            if touched { return None; }
        }
        None
    };
    let (mut found, mut taken) = (vec![], BTreeSet::new());
    for pc in 0..f.code.len() {
        if taken.contains(&pc) || join(pc).is_none() { continue; }
        let mut adds = vec![pc];
        while adds.len() + 1 < MOST_PARTS {
            let last = adds[adds.len() - 1];
            let Some(at) = join(last).and_then(|(dst, ..)| next(last, dst)) else { break };
            adds.push(at);
        }
        // The operand of the last one has no instruction that could load it.
        if matches!(join(adds[adds.len() - 1]), Some((_, _, Operand::Const(_)))) { adds.pop(); }
        while adds.len() > 1 {
            let Some((_, first, _)) = join(adds[0]) else { break };
            let mut written = false;
            for at in adds[0] + 1..adds[adds.len() - 1] {
                if !adds.contains(&at) { f.code[at].op.visit(&mut |r, writes| written |= writes && r == first); }
            }
            if !written {
                taken.extend(adds.iter().copied());
                found.push(Chain { first, adds });
                break;
            }
            adds.remove(0);
        }
    }
    found
}

impl Chain {
    /// Join once. Every instruction keeps its place. Gives that of the join.
    pub(super) fn write(self, f: &mut Function) -> usize {
        let mut parts = vec![self.first];
        let last = self.adds[self.adds.len() - 1];
        for pc in self.adds {
            let Op::Binary { dst, rhs, .. } = std::mem::replace(&mut f.code[pc].op, Op::Nop) else { continue };
            if pc == last {
                if let Operand::Reg(r) = rhs { parts.push(r); }
                f.code[pc].op = Op::Concat { dst, parts: std::mem::take(&mut parts) };
                continue;
            }
            let kept = f.regs;
            f.regs += 1;
            parts.push(kept);
            f.code[pc].op = match rhs {
                Operand::Reg(src) => Op::Copy { dst: kept, src },
                Operand::Const(value) => Op::Const { dst: kept, value },
            };
        }
        last
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{infer, Builder};

    fn add(b: &mut Builder, dst: Reg, lhs: Reg, rhs: Reg) { b.emit(Op::Binary { dst, op: Arith::Add, lhs, rhs: Operand::Reg(rhs), in_place: false }); }

    /// The code after the pass. Parameter 0 is a number and 1 a text.
    fn joined(build: impl FnOnce(&mut Builder)) -> Vec<Op> {
        let mut b = Builder::new("f", 3);
        b.function().param_types = vec![Type::Num, Type::Text, Type::Any];
        build(&mut b);
        let rules = Rules::DOUBLE_NUMBERS.with(Rules::ADD_TEXT).with(Rules::ADD_FORMATS);
        let mut m = Module { rules, functions: vec![b.finish().unwrap()], init: vec![0], ..Module::default() };
        m.check().unwrap();
        let types = infer::module(&m);
        let chains = find(&m, &m.functions[0], &types[0], &Ends::of(&m.functions[0]));
        for c in chains { c.write(&mut m.functions[0]); }
        m.check().unwrap();
        m.functions[0].code.iter().map(|i| i.op.clone()).collect()
    }

    fn parts(ops: &[Op]) -> Vec<usize> {
        ops.iter().filter_map(|op| match op { Op::Concat { parts, .. } => Some(parts.len()), _ => None }).collect()
    }

    #[test]
    fn a_chain_is_joined_once_also_when_its_registers_are_used_again() {
        let ops = joined(|b| {
            let (sum, slash) = (b.reg(), b.reg());
            b.constant(slash, Const::text("/"));
            add(b, sum, 0, slash);
            add(b, sum, sum, 0);
            b.constant(slash, Const::text("-"));
            add(b, sum, sum, slash);
            b.ret([sum]);
        });
        let (sum, slash, kept) = (3, 4, 5);
        assert_eq!(ops[1..6], [
            Op::Copy { dst: kept, src: slash }, Op::Copy { dst: kept + 1, src: 0 }, Op::Const { dst: slash, value: Const::text("-") },
            Op::Concat { dst: sum, parts: vec![0, kept, kept + 1, slash] }, Op::Return { values: [sum].into() },
        ]);
    }

    #[test]
    fn an_operand_can_be_chosen_by_a_branch_but_not_passed_by() {
        let chosen = |leaves: bool| joined(|b| {
            let (sum, sign) = (b.reg(), b.reg());
            add(b, sum, 1, 0);
            let (other, end) = (b.label(), b.label());
            b.branch(2, false, other);
            b.constant(sign, Const::text("-"));
            b.jump(end);
            b.bind(other);
            b.constant(sign, Const::text(""));
            if !leaves { b.bind(end); }
            add(b, sum, sum, sign);
            if leaves { b.bind(end); }
            b.ret([sum]);
        });
        assert_eq!(parts(&chosen(false)), [3]);
        assert!(parts(&chosen(true)).is_empty());
    }

    #[test]
    fn what_is_seen_or_can_run_code_is_not_joined_later() {
        // Another reader of the first text.
        assert!(parts(&joined(|b| {
            let (one, two) = (b.reg(), b.reg());
            add(b, one, 1, 0);
            add(b, two, one, 0);
            b.ret([one, two]);
        })).is_empty());
        // An operand of any type, whose conversion can do anything.
        assert!(parts(&joined(|b| {
            let sum = b.reg();
            add(b, sum, 1, 2);
            add(b, sum, sum, 0);
            b.ret([sum]);
        })).is_empty());
        // Numbers add up before they are joined.
        assert!(parts(&joined(|b| {
            let sum = b.reg();
            add(b, sum, 0, 0);
            add(b, sum, sum, 1);
            b.ret([sum]);
        })).is_empty());
        // The first operand is another one by then, so the chain starts behind it.
        assert_eq!(parts(&joined(|b| {
            let sum = b.reg();
            add(b, sum, 1, 0);
            b.constant(1, Const::text("x"));
            add(b, sum, sum, 0);
            add(b, sum, sum, 1);
            b.ret([sum]);
        })), [3]);
    }
}
