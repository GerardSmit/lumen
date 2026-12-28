//! One text for a chain of additions.
//!
//! `a + "/" + b + "/" + c` makes a text for each `+`, of which only the last one stays. Where one operand of the
//! first addition is a text, all of them join. Then the additions before the last one only keep their right
//! operand, and the last one is an [`Op::Concat`] of all of them, which runs no code of the program. An operand
//! that the types do not say to be a text or a number becomes one in the place of its addition (see
//! [`Intrinsic::TextAddend`]), which does and raises there what the addition did. The first operand stays where it
//! is, or gets a copy when something writes its register before the join. What makes an operand can do
//! anything meanwhile, also with branches, as long as control that passes the first addition comes to the last one
//! or leaves the function.
use super::infer::Types;
use super::live::Ends;
use super::{Arith, Const, Function, Intrinsic, Module, Op, Operand, Reg, Rules, Type};
use crate::aot_abi::dynamic as abi;
use std::collections::BTreeSet;

/// The operands that the runtime joins at once.
const MOST_PARTS: usize = 8;
/// Instructions looked at between two additions.
const MOST_BETWEEN: usize = 64;

/// The additions of a chain, in order, and the left operand of the first one. Those in `other`, and that operand
/// with `converts`, add what may be no text and no number.
pub(super) struct Chain {
    first: Reg,
    converts: bool,
    adds: Vec<usize>,
    other: BTreeSet<usize>,
    /// The register of the operand of the first addition that is read where it is, when something writes it meanwhile.
    saved: Option<Reg>,
    /// An immediately following addition with this text as its right operand.
    prefix: Option<(usize, Reg, Reg)>,
}

/// A chain that joins once.
pub(super) struct Joined {
    /// Where it does.
    pub at: usize,
    /// Whether code of the program can run right before the join.
    pub runs: bool,
    /// What goes right before instructions.
    pub before: Vec<(usize, Op)>,
}

/// Whether the function may have chains.
pub(super) fn hinted(m: &Module, f: &Function) -> bool {
    if m.library.hooks.iter().any(|(h, _)| matches!(h, abi::Hook::Add | abi::Hook::ReflectedAdd | abi::Hook::Concat)) { return false; }
    let adds = f.code.iter().enumerate().filter(|(pc, i)| matches!(i.op, Op::Binary { op: Arith::Add, .. }) && joining(m.rules_at(f, *pc)));
    adds.take(2).count() == 2 && (f.param_types.contains(&Type::Text)
        || f.code.iter().any(|i| matches!(i.op, Op::Const { value: Const::Text(_), .. } | Op::Concat { .. } | Op::Format { .. })))
}

/// Whether the function may have parts of a join for [`plain`].
pub(super) fn formats(f: &Function) -> bool {
    f.code.iter().any(|i| matches!(i.op, Op::Concat { .. })) && f.code.iter().any(|i| matches!(i.op, Op::Format { .. }))
}

/// The instructions that only make a text of a number for a join behind them, which shows numbers in the same way.
pub(super) fn plain(f: &Function, types: &Types, ends: &Ends, enters: &BTreeSet<usize>) -> Vec<usize> {
    let mut found = vec![];
    let handlers = handlers(f);
    for (pc, i) in f.code.iter().enumerate() {
        let Op::Concat { parts, .. } = &i.op else { continue };
        for &part in parts.iter().filter(|&&r| ends.ends(pc, r) && handlers.iter().all(|&h| ends.free_at(h, r))) {
            for at in (0..pc).rev().take(MOST_BETWEEN) {
                if enters.contains(&(at + 1)) { break; }
                if let Op::Format { dst, src, quoted: false, spec: None } = f.code[at].op {
                    if dst == part {
                        if shown(types.get(at, src)) && types.get(at, src) != Type::Text { found.push(at); }
                        break;
                    }
                }
                let mut touched = f.code[at].op.target().is_some();
                f.code[at].op.visit(&mut |r, _| touched |= r == part);
                if touched { break; }
            }
        }
    }
    found
}

fn handlers(f: &Function) -> Vec<usize> {
    let inside = f.code.iter().filter_map(|i| if let Op::Enter { handler, .. } = i.op { Some(handler) } else { None });
    f.frame_handler.iter().map(|h| h.at).chain(inside).collect()
}

fn shown(t: Type) -> bool { matches!(t, Type::Text | Type::Num | Type::Int | Type::Int32 | Type::Float32) }

fn joining(rules: Rules) -> bool { rules.has(Rules::ADD_TEXT) && rules.has(Rules::ADD_FORMATS) }

pub(super) fn find(m: &Module, f: &Function, types: &Types, ends: &Ends) -> Vec<Chain> {
    if !hinted(m, f) { return vec![]; }
    // The result and the operands of an addition, and their types.
    let sum = |pc: usize| {
        let Op::Binary { dst, op: Arith::Add, lhs, ref rhs, .. } = f.code[pc].op else { return None };
        let left = types.get(pc, lhs);
        let right = match rhs {
            Operand::Reg(r) => types.get(pc, *r),
            Operand::Const(Const::Num(_)) => Type::Num,
            Operand::Const(Const::Int(_)) => Type::Int,
            Operand::Const(_) => return None,
        };
        joining(m.rules_at(f, pc)).then_some((dst, lhs, rhs, left, right))
    };
    // Those of one that joins texts, whatever was added before.
    let join = |pc: usize| sum(pc).filter(|&(.., left, right)| left == Type::Text || right == Type::Text);
    let handlers = handlers(f);
    let jumps: Vec<(usize, usize)> = f.code.iter().enumerate().filter_map(|(pc, i)| Some((pc, i.op.target()?))).collect();
    // Control passes both or neither, and nobody else sees what the first one gave.
    let paired = |a: usize, b: usize, r: Reg, dst: Reg| {
        let inside = |pc: usize| a < pc && pc < b;
        let comes = |pc: usize| a < pc && pc <= b;
        (dst == r || ends.ends(b, r)) && handlers.iter().all(|&h| !comes(h) && ends.free_at(h, r))
            && jumps.iter().all(|&(from, to)| inside(from) == comes(to))
    };
    let next = |a: usize, r: Reg| {
        for pc in (a + 1..f.code.len()).take(MOST_BETWEEN) {
            if let Some((dst, lhs, rhs, ..)) = sum(pc) {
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
            // The chain that has the next one was found from an earlier start, and begins with this sum.
            let Some(at) = sum(last).and_then(|(dst, ..)| next(last, dst)).filter(|at| !taken.contains(at)) else { break };
            adds.push(at);
        }
        // The operand of the last one has no instruction that could load it.
        if matches!(sum(adds[adds.len() - 1]), Some((_, _, Operand::Const(_), ..))) { adds.pop(); }
        let Some(&last) = adds.last() else { continue };
        let Some((_, first, rhs, left, _)) = sum(pc) else { continue };
        let converts = !shown(left);
        // The first operand is read where it is, or the text behind one that is not.
        let read = match rhs { Operand::Reg(r) if converts => *r, _ => first };
        let mut written = false;
        for at in (pc + 1..last).filter(|at| !adds.contains(at)) { f.code[at].op.visit(&mut |r, writes| written |= writes && r == read); }
        let other: BTreeSet<_> = adds.iter().copied().filter(|&at| sum(at).is_some_and(|(.., right)| !shown(right))).collect();
        // In x + (a + b), only flatten the right operand after proving it
        // joins texts. In particular x + (1 + 2) must still add the numbers.
        let prefix = (|| {
            if adds.len() + 2 > MOST_PARTS || other.contains(&last) || last + 1 >= f.code.len() { return None; }
            let at = last + 1;
            let (temp, ..) = sum(last)?;
            let (dst, head, right, ty, _) = sum(at)?;
            if head == temp || *right != Operand::Reg(temp) || !shown(ty) || taken.contains(&at)
                || m.rules_at(f, last) != m.rules_at(f, at) || !paired(last, at, temp, dst) { return None; }
            Some((at, head, dst))
        })();
        if adds.len() == 1 && (prefix.is_none() || converts) { continue; }
        taken.extend(adds.iter().copied());
        if let Some((at, ..)) = prefix { taken.insert(at); }
        found.push(Chain { first, converts, adds, other, saved: written.then_some(read), prefix });
    }
    found
}

impl Chain {
    /// Join once. Every instruction keeps its place.
    pub(super) fn write(self, f: &mut Function) -> Joined {
        let (mut parts, mut runs, mut before) = (vec![], false, vec![]);
        let (first, last) = (self.adds[0], self.adds[self.adds.len() - 1]);
        let at = self.prefix.map_or(last, |p| p.0);
        // A register whose word is another one by the join.
        let stays = |r: Reg, f: &mut Function, before: &mut Vec<(usize, Op)>| {
            if self.saved != Some(r) { return r; }
            f.regs += 1;
            before.push((first, Op::Copy { dst: f.regs - 1, src: r }));
            f.regs - 1
        };
        for pc in self.adds {
            let Op::Binary { dst, rhs, .. } = std::mem::replace(&mut f.code[pc].op, Op::Nop) else { continue };
            let other = self.other.contains(&pc);
            if pc == last && !other {
                if first == last { parts.push(self.first); }
                if let Operand::Reg(r) = rhs { parts.push(r); }
                let dst = if let Some((_, head, out)) = self.prefix {
                    parts.insert(0, head);
                    out
                } else { dst };
                f.code[at].op = Op::Concat { dst, parts: std::mem::take(&mut parts) };
                continue;
            }
            let kept = f.regs;
            f.regs += 1;
            if pc == first {
                if let (true, &Operand::Reg(text)) = (self.converts, &rhs) {
                    parts = vec![kept, stays(text, f, &mut before)];
                    f.code[pc].op = Op::library(kept, Intrinsic::TextAddend, [self.first]);
                    continue;
                }
                parts.push(stays(self.first, f, &mut before));
            }
            parts.push(kept);
            if pc == last {
                if let Operand::Reg(src) = rhs {
                    before.push((pc, Op::library(kept, Intrinsic::TextAddend, [src])));
                    runs = true;
                }
                f.code[pc].op = Op::Concat { dst, parts: std::mem::take(&mut parts) };
                continue;
            }
            f.code[pc].op = match rhs {
                Operand::Reg(src) if other => Op::library(kept, Intrinsic::TextAddend, [src]),
                Operand::Reg(src) => Op::Copy { dst: kept, src },
                Operand::Const(value) => Op::Const { dst: kept, value },
            };
        }
        Joined { at, runs, before }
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
        let before: Vec<_> = chains.into_iter().flat_map(|c| c.write(&mut m.functions[0]).before).collect();
        super::super::splice::replace(&mut m.functions[0], |pc, op, out| {
            out.extend(before.iter().filter(|(at, _)| *at == pc).map(|(_, op)| op.clone()));
            out.push(op);
        });
        // Check prunes the Nops that preserve positions during the join.
        let rewritten = m.functions[0].code.iter().map(|i| i.op.clone()).collect();
        m.check().unwrap();
        rewritten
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
    fn an_addition_belongs_to_one_chain_whatever_start_leads_to_it() {
        // The left operands of the first additions are other values by the end. The second addition leads to the
        // last two as well as the first.
        let ops = joined(|b| {
            let r = b.regs(5);
            b.constant(r, Const::text("a"));
            add(b, r + 1, r, 0);
            b.constant(r, Const::text("b"));
            add(b, r + 2, r + 1, r);
            b.constant(r + 1, Const::text("c"));
            add(b, r + 3, r + 2, r + 1);
            add(b, r + 4, r + 3, 2);
            b.ret([r + 4]);
        });
        assert_eq!(parts(&ops), [5]);
    }

    #[test]
    fn a_text_suffix_can_join_straight_into_its_destination() {
        let ops = joined(|b| {
            let (tail, mark) = (b.reg(), b.reg());
            b.constant(mark, Const::text(":"));
            add(b, tail, 0, mark);
            add(b, 1, 1, tail);
            b.ret([1]);
        });
        assert_eq!(ops[1..3], [Op::Nop, Op::Concat { dst: 1, parts: vec![1, 0, 4] }]);
        assert_eq!(parts(&joined(|b| {
            let tail = b.reg();
            add(b, tail, 0, 1);
            add(b, tail, tail, 0);
            add(b, 1, 1, tail);
            b.ret([1]);
        })), [4]);
        for (lhs, rhs, kept) in [(0, 0, false), (1, 0, true), (2, 1, false)] {
            let ops = joined(|b| {
                let tail = b.reg();
                add(b, tail, lhs, rhs);
                add(b, 1, 1, tail);
                if kept { b.ret([1, tail]); } else { b.ret([1]); }
            });
            assert!(parts(&ops).is_empty());
        }
    }

    #[test]
    fn a_number_joins_without_a_text_of_its_own() {
        let kept = |src: Reg, reads_again: bool| {
            let mut b = Builder::new("f", 3);
            b.function().param_types = vec![Type::Num, Type::Text, Type::Any];
            let (first, mark, out) = (b.reg(), b.reg(), b.reg());
            b.emit(Op::Format { dst: first, src, quoted: false, spec: None });
            b.constant(mark, Const::text(":"));
            b.emit(Op::Concat { dst: out, parts: vec![first, mark] });
            if reads_again { b.ret([out, first]); } else { b.ret([out]); }
            let mut m = Module { functions: vec![b.finish().unwrap()], init: vec![0], ..Module::default() };
            m.check().unwrap();
            let (types, f) = (infer::module(&m), &m.functions[0]);
            plain(f, &types[0], &Ends::of(f), &super::super::live::entered(f)).is_empty()
        };
        assert_eq!([(0, false), (0, true), (1, false), (2, false)].map(|(src, again)| kept(src, again)), [false, true, true, true]);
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
    fn an_operand_of_any_type_is_converted_where_it_was_added() {
        let sum = 3;
        let addend = |dst, src| Op::library(dst, Intrinsic::TextAddend, [src]);
        let ops = joined(|b| {
            let sum = b.reg();
            add(b, sum, 1, 2);
            add(b, sum, sum, 0);
            b.ret([sum]);
        });
        assert_eq!(ops[..2], [addend(4, 2), Op::Concat { dst: sum, parts: vec![1, 4, 0] }]);
        // The first one, before the text it is added to, and the last one, before the join.
        let ops = joined(|b| {
            let sum = b.reg();
            add(b, sum, 2, 1);
            add(b, sum, sum, 2);
            b.ret([sum]);
        });
        assert_eq!(ops[..3], [addend(4, 2), addend(5, 2), Op::Concat { dst: sum, parts: vec![4, 1, 5] }]);
        // That text is another one by then, so the join gets a copy.
        let ops = joined(|b| {
            let sum = b.reg();
            add(b, sum, 2, 1);
            b.constant(1, Const::text("x"));
            add(b, sum, sum, 2);
            add(b, sum, sum, 0);
            b.ret([sum]);
        });
        assert_eq!(ops[..2], [Op::Copy { dst: 5, src: 1 }, addend(4, 2)]);
        assert_eq!(ops[3..5], [addend(6, 2), Op::Concat { dst: sum, parts: vec![4, 5, 6, 0] }]);
        // Nothing says that these join.
        assert!(parts(&joined(|b| {
            let (sum, slash) = (b.reg(), b.reg());
            b.constant(slash, Const::text("/"));
            add(b, sum, 2, 0);
            add(b, sum, sum, 2);
            b.ret([sum, slash]);
        })).is_empty());
    }

    #[test]
    fn what_is_seen_is_not_joined_later() {
        // Another reader of the first text.
        assert!(parts(&joined(|b| {
            let (one, two) = (b.reg(), b.reg());
            add(b, one, 1, 0);
            add(b, two, one, 0);
            b.ret([one, two]);
        })).is_empty());

        // Numbers add up before they are joined.
        assert!(parts(&joined(|b| {
            let sum = b.reg();
            add(b, sum, 0, 0);
            add(b, sum, sum, 1);
            b.ret([sum]);
        })).is_empty());
    }

    #[test]
    fn a_first_operand_that_changes_before_the_join_is_copied() {
        let ops = joined(|b| {
            let sum = b.reg();
            add(b, sum, 1, 0);
            b.constant(1, Const::text("x"));
            add(b, sum, sum, 1);
            b.ret([sum]);
        });
        assert_eq!(ops[..4], [
            Op::Copy { dst: 5, src: 1 }, Op::Copy { dst: 4, src: 0 }, Op::Const { dst: 1, value: Const::text("x") },
            Op::Concat { dst: 3, parts: vec![5, 4, 1] },
        ]);
    }
}
