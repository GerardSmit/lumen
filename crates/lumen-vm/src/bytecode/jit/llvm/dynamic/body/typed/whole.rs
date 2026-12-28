//! Which numbers of a typed body are integers no greater than 2^53 and not -0, by how they are made. A register
//! of these also has its value as an integer in its [`Type::I64`] variable: a loop counter then counts,
//! compares and indexes without a conversion. The double stays what the language sees, and always equals it.
use super::{uses, Intrinsic, Kind, Regs, Rhs, Typed};
use super::super::super::twin::Act;
use crate::ir::{Arith, Const, Node};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Whole = BTreeSet<u32>;

pub(super) const EXACT: i64 = 1 << 53;

/// The integer a constant is.
pub(super) fn constant(value: &Const) -> Option<i64> {
    match value {
        Const::Num(n) if n.fract() == 0.0 && n.abs() <= EXACT as f64 && (*n != 0.0 || n.is_sign_positive()) => Some(*n as i64),
        _ => None,
    }
}

/// The register the operation leaves such a number in, when it does.
pub(super) fn made(act: &Act, whole: &Whole) -> Option<u32> {
    let has = |r: &u32| whole.contains(r);
    match act {
        Act::Set(r, value) => constant(value).map(|_| *r),
        Act::Copy(a, b) | Act::Step(a, b, _) => has(b).then_some(*a),
        Act::Arith(op, a, ..) if op.number().is_none() => Some(*a),
        Act::Invert(a, _) | Act::Library { dst: a, id: Intrinsic::MultiplyInt32 | Intrinsic::BitCountLeadingZeros32, .. } => Some(*a),
        Act::Arith(Arith::Add | Arith::Sub, a, x, y) => {
            let right = match y { Rhs::Reg(r) => has(r), Rhs::Const(k) => constant(k).is_some() };
            (has(x) && right).then_some(*a)
        }
        _ => None,
    }
}

impl Typed {
    /// Solve which numbers before each instruction are of this sort on every path.
    pub(super) fn find_whole(&mut self, edges: &[(Node, Node)]) {
        let start = (self.first, 0);
        let numbers = |regs: &Regs| -> Whole { regs.iter().filter(|(_, k)| **k == Kind::Num).map(|(&r, _)| r).collect() };
        let mut found: BTreeMap<Node, Whole> = self.states.iter().map(|(&n, regs)| (n, numbers(regs))).collect();
        if let Some(first) = found.get_mut(&start) { first.clear(); }
        loop {
            let mut changed = false;
            for &(from, to) in edges {
                let after = self.after(from, &found[&from]);
                if let Some(into) = found.get_mut(&to) {
                    let before = into.len();
                    into.retain(|r| after.contains(r));
                    changed |= into.len() != before;
                }
            }
            if !changed { break; }
        }
        self.whole = found;
    }

    fn after(&self, node: Node, before: &Whole) -> Whole {
        let (mut whole, pc) = (before.clone(), node.1);
        for act in &self.acts[&pc] {
            let result = match act {
                _ if self.counts.contains(&pc) => uses(act, &Regs::new(), false).and_then(|u| u.writes.first().copied()),
                Act::Index { value, store: false, .. } if self.integers.contains(&pc) => self.policy_at(pc).native(act, &self.states[&node]).map(|_| *value),
                _ => made(act, &whole),
            };
            match uses(act, &Regs::new(), false) {
                None => whole.clear(),
                Some(u) => u.writes.iter().for_each(|r| { whole.remove(r); }),
            }
            whole.extend(result);
        }
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_integers_that_are_not_minus_zero_count() {
        let of = |n: f64| constant(&Const::Num(n));
        assert_eq!([0.0, 5.0, -3.0, 9007199254740992.0].map(of), [Some(0), Some(5), Some(-3), Some(EXACT)]);
        for n in [-0.0, 0.5, f64::NAN, f64::INFINITY, 9007199254740994.0] { assert_eq!(of(n), None, "{n}"); }
        let whole = Whole::from([1, 2]);
        assert_eq!(made(&Act::Step(3, 1, 1), &whole), Some(3));
        assert_eq!(made(&Act::Step(3, 4, 1), &whole), None);
        assert_eq!(made(&Act::Arith(Arith::Add, 3, 1, Rhs::Reg(2)), &whole), Some(3));
        assert_eq!(made(&Act::Arith(Arith::Add, 3, 1, Rhs::Const(Const::Num(0.5))), &whole), None);
        // The operands need not be integral for the result to be a word.
        for op in [Arith::Xor, Arith::Or, Arith::And, Arith::Shl, Arith::Shr, Arith::UShr] {
            assert_eq!(made(&Act::Arith(op, 3, 5, Rhs::Reg(4)), &whole), Some(3));
        }
        assert_eq!(made(&Act::Invert(3, 4), &whole), Some(3));
        // A product can be -0.
        assert_eq!(made(&Act::Arith(Arith::Mul, 3, 1, Rhs::Reg(2)), &whole), None);
    }
}
