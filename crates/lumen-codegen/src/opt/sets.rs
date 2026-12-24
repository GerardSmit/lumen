//! Which small integers a value may be, from the branches taken to reach a block.
//!
//! Dynamic values are told apart by comparing and masking small tag numbers, and each operation
//! tests its operands again. A value known to be one of a few numbers answers later tests; one
//! known to be a single number, however large, is that constant.

use super::const_of;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

/// The numbers below 64 by bit, and whether any larger one is possible: `one`, when it can only be that.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Set {
    small: u64,
    large: bool,
    one: Option<u64>,
}

const ANY: Set = Set { small: u64::MAX, large: true, one: None };

/// A condition that depends on one value: true for the numbers in `small`, false for the others
/// below 64, and `large` (when known) for all from 64 on. `one`: whether it tells that number, from 64
/// on, from all others, and is true for it.
struct Test {
    value: Value,
    small: u64,
    large: Option<bool>,
    one: Option<(u64, bool)>,
}

/// What is known in the current dominator scope.
#[derive(Default)]
pub(super) struct Sets {
    known: FastMap<Value, Set>,
    log: Vec<(Value, Option<Set>)>,
}

fn below(n: u64) -> u64 {
    if n >= 64 { u64::MAX } else { (1 << n) - 1 }
}

/// The value `v` widens, which has the same number.
fn root(func: &Function, v: Value) -> Value {
    let v = func.resolve(v);
    if let ValueDef::Result(i, 0) = func.values[v.index()].def {
        if let InstData::Convert { op: ConvOp::Uext, arg, .. } = *func.inst(i) {
            return func.resolve(arg);
        }
    }
    v
}

/// `v` as bit `n` of the constant `k`: `(k >> n) & 1`.
fn bit_of(func: &Function, v: Value) -> Option<(Value, u64)> {
    let binary = |v: Value| match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, 0) => match *func.inst(i) {
            InstData::Binary { op, args } => Some((op, args)),
            _ => None,
        },
        _ => None,
    };
    let (BinaryOp::Band, [shifted, one]) = binary(v)? else { return None };
    if const_of(func, one) != Some(1) {
        return None;
    }
    let (BinaryOp::Ushr, [k, n]) = binary(shifted)? else { return None };
    let k = const_of(func, k)?;
    // The amount counts modulo the width.
    let k = if func.value_type(v) == Type::I32 { k | k << 32 } else { k };
    Some((root(func, n), k))
}

/// A number of the width of `v`.
fn of_width(func: &Function, v: Value, n: u64) -> u64 {
    if func.value_type(v) == Type::I32 { n as u32 as u64 } else { n }
}

fn test(func: &Function, cc: IntCC, args: [Value; 2]) -> Option<Test> {
    let c = of_width(func, args[1], const_of(func, args[1])?);
    let mut one = None;
    let (value, small, large) = match cc {
        IntCC::Eq | IntCC::Ne => {
            if let (0, Some((value, k))) = (c, bit_of(func, args[0])) {
                (value, !k, None)
            } else if c < 64 {
                (root(func, args[0]), 1 << c, Some(false))
            } else {
                one = Some((c, cc == IntCC::Eq));
                (root(func, args[0]), 0, None)
            }
        }
        IntCC::Ult | IntCC::Uge => (root(func, args[0]), below(c), (c <= 64).then_some(false)),
        IntCC::Ule | IntCC::Ugt => (root(func, args[0]), below(c.saturating_add(1)), (c < 64).then_some(false)),
        _ => return None,
    };
    let negated = matches!(cc, IntCC::Ne | IntCC::Uge | IntCC::Ugt);
    Some(if negated {
        Test { value, small: !small, large: large.map(|l| !l), one }
    } else {
        Test { value, small, large, one }
    })
}

impl Sets {
    pub(super) fn mark(&self) -> usize {
        self.log.len()
    }

    /// Forget what was learned since `mark`.
    pub(super) fn undo(&mut self, mark: usize) {
        for (v, old) in self.log.drain(mark..).rev() {
            match old {
                Some(s) => self.known.insert(v, s),
                None => self.known.remove(&v),
            };
        }
    }

    /// `cond` is nonzero (`truth`) or zero in the current scope.
    pub(super) fn assume(&mut self, func: &Function, cond: Value, truth: bool) {
        let ValueDef::Result(i, 0) = func.values[cond.index()].def else { return };
        let InstData::IntCmp { cc, args } = *func.inst(i) else { return };
        let Some(t) = test(func, cc, args) else { return };
        let old = self.known.get(&t.value).copied();
        let was = old.unwrap_or(ANY);
        let large = was.large && t.large.is_none_or(|l| l == truth);
        let now = Set {
            small: was.small & if truth { t.small } else { !t.small },
            large,
            one: t.one.filter(|&(_, is)| is == truth).map(|(c, _)| c).or(was.one).filter(|_| large),
        };
        // (Nothing left: the edge is never taken.)
        if now == was || now.small == 0 && !now.large {
            return;
        }
        self.log.push((t.value, old));
        self.known.insert(t.value, now);
    }

    /// The outcome of a compare, when what is known decides it.
    pub(super) fn decide(&self, func: &Function, cc: IntCC, args: [Value; 2]) -> Option<bool> {
        if self.known.is_empty() {
            return None;
        }
        let t = test(func, cc, args)?;
        let s = self.known.get(&t.value)?;
        if let (Some((c, is)), Some(one), 0) = (t.one, s.one, s.small) {
            return Some((one == c) == is);
        }
        if s.small & !t.small == 0 && (!s.large || t.large == Some(true)) {
            Some(true)
        } else if s.small & t.small == 0 && (!s.large || t.large == Some(false)) {
            Some(false)
        } else {
            None
        }
    }

    /// The number `v` is known to be.
    pub(super) fn single(&self, func: &Function, v: Value) -> Option<u64> {
        if self.known.is_empty() || !func.value_type(v).is_int() {
            return None;
        }
        let s = self.known.get(&root(func, v))?;
        if s.large {
            return s.one.filter(|_| s.small == 0);
        }
        s.small.is_power_of_two().then(|| s.small.trailing_zeros() as u64)
    }
}
