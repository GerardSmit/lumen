//! Which integers a value may be, from the branches taken to reach a block.
//!
//! Dynamic values are told apart by comparing and masking small tag numbers and the ids of what
//! describes them, and each operation tests its operands again. A value known to be one of a few
//! numbers answers later tests; one known to be a single number is that constant.

use super::const_of;
use crate::ir::*;

/// The numbers below 64 by bit, and which larger ones are possible.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Set {
    small: u64,
    large: Large,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Large {
    Any,
    /// The first so many of these, in order; the others are 0.
    Few([u64; FEW], usize),
}

const FEW: usize = 8;
const NONE: Large = Large::Few([0; FEW], 0);
const ANY: Set = Set { small: u64::MAX, large: Large::Any };

impl Large {
    fn few(&self) -> Option<&[u64]> {
        if let Large::Few(all, n) = self { Some(&all[..*n]) } else { None }
    }

    /// Those of `from` that `keep` takes.
    fn of(from: impl Iterator<Item = u64>, keep: impl Fn(u64) -> bool) -> Large {
        let (mut all, mut n) = ([0; FEW], 0);
        for k in from.filter(|&k| keep(k)) {
            if all[..n].contains(&k) {
                continue;
            }
            if n == FEW {
                return Large::Any;
            }
            all[n] = k;
            n += 1;
        }
        all[..n].sort_unstable();
        Large::Few(all, n)
    }
}

impl Set {
    fn is_empty(&self) -> bool {
        self.small == 0 && self.large == NONE
    }

    fn or(self, other: Set) -> Set {
        let large = match (self.large.few(), other.large.few()) {
            (Some(a), Some(b)) => Large::of(a.iter().chain(b).copied(), |_| true),
            _ => Large::Any,
        };
        Set { small: self.small | other.small, large }
    }
}

/// A condition that depends on one value: true for the numbers in `small`, false for the others
/// below 64, and `large` (when known) for all from 64 on.
struct Test {
    value: Value,
    small: u64,
    large: Option<bool>,
    /// The constant that a value from 64 on is compared with.
    with: Option<(IntCC, u64)>,
}

impl Test {
    /// How it comes out for `n`, one from 64 on.
    fn of(&self, n: u64) -> Option<bool> {
        match self.with {
            Some((cc, c)) => Some(match cc {
                IntCC::Eq => n == c,
                IntCC::Ne => n != c,
                IntCC::Ult => n < c,
                IntCC::Ule => n <= c,
                IntCC::Ugt => n > c,
                IntCC::Uge => n >= c,
                _ => return None,
            }),
            None => self.large,
        }
    }

    /// What `was` is once it came out as `truth`.
    fn narrow(&self, was: Set, truth: bool) -> Set {
        let large = match was.large.few() {
            Some(few) => Large::of(few.iter().copied(), |n| self.of(n) != Some(!truth)),
            None if self.large == Some(!truth) => NONE,
            None => match self.with {
                Some((cc, c)) if c >= 64 && cc == if truth { IntCC::Eq } else { IntCC::Ne } => Large::of([c].into_iter(), |_| true),
                _ => Large::Any,
            },
        };
        Set { small: was.small & if truth { self.small } else { !self.small }, large }
    }

    /// Those of `was` that it is sure to come out as true for.
    fn sure(&self, was: Set) -> Set {
        let large = match was.large.few() {
            Some(few) => Large::of(few.iter().copied(), |n| self.of(n) == Some(true)),
            None if self.large == Some(true) => Large::Any,
            None => NONE,
        };
        Set { small: was.small & self.small, large }
    }
}

/// What is known in the current dominator scope.
#[derive(Default)]
pub(super) struct Sets {
    /// By value: 1 + the number of its set in `sets`, 0 for none (empty before the first).
    known: Vec<u32>,
    sets: Vec<Set>,
    /// Of each of `sets`: whose it is, and what `known` had before it.
    log: Vec<(Value, u32)>,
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

fn test(func: &Function, cc: IntCC, args: [Value; 2]) -> Option<Test> {
    let c = const_of(func, args[1])?;
    let mut with = Some((cc, c));
    let (value, small, large) = match cc {
        IntCC::Eq | IntCC::Ne => {
            if let (0, Some((value, k))) = (c, bit_of(func, args[0])) {
                with = None;
                (value, !k, None)
            } else if c < 64 {
                (root(func, args[0]), 1 << c, Some(false))
            } else {
                (root(func, args[0]), 0, None)
            }
        }
        IntCC::Ult | IntCC::Uge => (root(func, args[0]), below(c), (c <= 64).then_some(false)),
        IntCC::Ule | IntCC::Ugt => (root(func, args[0]), below(c.saturating_add(1)), (c < 64).then_some(false)),
        _ => return None,
    };
    let negated = matches!(cc, IntCC::Ne | IntCC::Uge | IntCC::Ugt);
    Some(if negated {
        Test { value, small: !small, large: large.map(|l| !l), with }
    } else {
        Test { value, small, large, with }
    })
}

/// The comparison that `cond` is.
fn test_of(func: &Function, cond: Value) -> Option<Test> {
    let ValueDef::Result(i, 0) = func.values[func.resolve(cond).index()].def else { return None };
    let InstData::IntCmp { cc, args } = *func.inst(i) else { return None };
    test(func, cc, args)
}

/// The value that all of `cond`, comparisons any of which holds, are of, and what `left` says is left of it
/// for any of them.
fn any_of(func: &Function, cond: Value, left: &impl Fn(&Test) -> Set, depth: usize) -> Option<(Value, Set)> {
    if let Some(t) = test_of(func, cond) {
        return Some((t.value, left(&t)));
    }
    let ValueDef::Result(i, 0) = func.values[func.resolve(cond).index()].def else { return None };
    let &InstData::Binary { op: BinaryOp::Bor, args: [a, b] } = func.inst(i) else { return None };
    let depth = depth.checked_sub(1)?;
    let ((x, a), (y, b)) = (any_of(func, a, left, depth)?, any_of(func, b, left, depth)?);
    (x == y).then(|| (x, a.or(b)))
}

impl Sets {
    pub(super) fn mark(&self) -> usize {
        self.log.len()
    }

    /// Forget what was learned since `mark`.
    pub(super) fn undo(&mut self, mark: usize) {
        for (v, old) in self.log.drain(mark..).rev() {
            self.known[v.index()] = old;
        }
        self.sets.truncate(mark);
    }

    fn of(&self, v: Value) -> Option<Set> {
        let n = self.known.get(v.index())?.checked_sub(1)?;
        Some(self.sets[n as usize])
    }

    /// `cond` is nonzero (`truth`) or zero in the current scope.
    pub(super) fn assume(&mut self, func: &Function, cond: Value, truth: bool) {
        let was = |v: Value| self.of(v).unwrap_or(ANY);
        let known = match test_of(func, cond) {
            Some(t) => Some((t.value, t.narrow(was(t.value), truth))),
            None if truth => any_of(func, cond, &|t| t.narrow(was(t.value), true), FEW),
            None => None,
        };
        let Some((value, now)) = known else { return };
        // (Nothing left: the edge is never taken.)
        if now == was(value) || now.is_empty() {
            return;
        }
        if self.known.len() <= value.index() {
            self.known.resize(func.values.len(), 0);
        }
        self.sets.push(now);
        let old = std::mem::replace(&mut self.known[value.index()], self.sets.len() as u32);
        self.log.push((value, old));
    }

    /// The outcome of a compare, when what is known decides it.
    pub(super) fn decide(&self, func: &Function, cc: IntCC, args: [Value; 2]) -> Option<bool> {
        if self.sets.is_empty() {
            return None;
        }
        let t = test(func, cc, args)?;
        let s = self.of(t.value)?;
        let (mut yes, mut no) = (s.small & t.small != 0, s.small & !t.small != 0);
        let mut also = |truth: bool| if truth { yes = true } else { no = true };
        match s.large.few() {
            Some(few) => {
                for &n in few {
                    also(t.of(n)?);
                }
            }
            None => also(t.large?),
        }
        (yes != no).then_some(yes)
    }

    /// Whether one of the comparisons of a value that `cond` is any of holds for all it can be.
    pub(super) fn any_holds(&self, func: &Function, cond: Value) -> bool {
        let was = |v: Value| self.of(v).unwrap_or(ANY);
        !self.sets.is_empty() && any_of(func, cond, &|t| t.sure(was(t.value)), FEW).is_some_and(|(v, now)| now != ANY && now == was(v))
    }

    /// The number `v` is known to be.
    pub(super) fn single(&self, func: &Function, v: Value) -> Option<u64> {
        if self.sets.is_empty() || !func.value_type(v).is_int() {
            return None;
        }
        let s = self.of(root(func, v))?;
        match s.large.few()? {
            [] => s.small.is_power_of_two().then(|| s.small.trailing_zeros() as u64),
            &[n] => (s.small == 0).then_some(n),
            _ => None,
        }
    }
}
