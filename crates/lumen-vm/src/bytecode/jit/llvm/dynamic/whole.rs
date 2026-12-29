//! Which numbers are integers no greater than 2^53 and not -0, by how they are made, and between which two integers
//! they lie. Code that keeps one of these also as an integer counts, compares and indexes without a conversion. The
//! double stays what the language sees, and always equals it.
use super::body::typed::writes;
use super::twin::{Act, Rhs};
use crate::aot_abi::dynamic::{Intrinsic, Rules};
use crate::bytecode::CmpOp;
use crate::bytecode::jit::emit;
use crate::ir::{Arith, Const, Inst, Op};
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FunctionBuilder, IntCC, Type, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const EXACT: i64 = 1 << 53;

/// Both ends are included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range { pub lo: i64, pub hi: i64 }

impl Range {
    pub const ALL: Self = Self { lo: -EXACT, hi: EXACT };
    /// A 32-bit word, with or without a sign.
    pub const WORD: Self = Self { lo: i32::MIN as i64, hi: u32::MAX as i64 };

    pub fn new(lo: i64, hi: i64) -> Self { Self { lo, hi } }
    pub fn holds(self, other: Self) -> bool { self.lo <= other.lo && other.hi <= self.hi }
    pub fn join(self, other: Self) -> Self { Self::new(self.lo.min(other.lo), self.hi.max(other.hi)) }
    fn meet(self, other: Self) -> Option<Self> {
        let both = Self::new(self.lo.max(other.lo), self.hi.min(other.hi));
        (both.lo <= both.hi).then_some(both)
    }
    /// What a loop can make of it that changed it from `before`. There are few of these, so solving ends.
    fn widened(self, before: Self) -> Self {
        let lo = [0, i64::from(i32::MIN)].into_iter().find(|lo| *lo <= self.lo).unwrap_or(-EXACT);
        let hi = [i64::from(i32::MAX), i64::from(u32::MAX)].into_iter().find(|hi| *hi >= self.hi).unwrap_or(EXACT);
        Self::new(if self.lo < before.lo { lo } else { self.lo }, if self.hi > before.hi { hi } else { self.hi })
    }
    /// What a check on the way into a loop lets pass: every word of the same sign.
    fn roomy(self) -> Self { self.join(if self.lo >= 0 { Self::new(0, Self::WORD.hi) } else { Self::WORD }) }
    /// A word that a language without signed words writes the same.
    fn plain_word(self) -> bool { self.lo >= 0 && self.hi <= i64::from(i32::MAX) }
}

/// The registers that hold such numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Whole(BTreeMap<u32, Range>);

impl Whole {
    pub fn contains(&self, r: &u32) -> bool { self.0.contains_key(r) }
    pub fn get(&self, r: u32) -> Option<Range> { self.0.get(&r).copied() }
    pub fn insert(&mut self, r: u32, range: Range) { self.0.insert(r, range); }
    pub fn remove(&mut self, r: &u32) { self.0.remove(r); }
    pub fn clear(&mut self) { self.0.clear(); }
    pub fn is_empty(&self) -> bool { self.0.is_empty() }
    pub fn retain(&mut self, mut keep: impl FnMut(&u32) -> bool) { self.0.retain(|r, _| keep(r)); }
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ { self.0.keys().copied() }

    /// What holds after an operation that leaves `made` in a register, when it does.
    pub fn after(&mut self, act: &Act, made: Option<(u32, Range)>) {
        match writes(act) {
            None => self.0.clear(),
            Some(written) => for r in written { self.0.remove(&r); },
        }
        self.0.extend(made);
    }

    /// Whether control can go to `to` behind a test, which tells something about what it looked at. It goes to `next`
    /// where the test does not send it elsewhere.
    pub fn passes(&mut self, act: &Act, next: usize, to: usize, rules: Rules) -> bool {
        match *act {
            Act::IfCmp { op, x, y, when, to: taken } if taken != next => self.compared(op, x, y, (to == taken) == when),
            Act::If { test, when, to: taken } if taken != next && rules.has(Rules::FALSY_ZERO) => self.tested(test, (to == taken) == when),
            _ => true,
        }
    }

    /// What holds where one of them counts as true or as false, or nothing when it cannot. Only zero is false.
    fn tested(&mut self, r: u32, answer: bool) -> bool {
        let Some(Range { lo, hi }) = self.get(r) else { return true };
        let left = if answer { Range::new(lo + i64::from(lo == 0), hi - i64::from(hi == 0)) } else { Range::new(lo.max(0), hi.min(0)) };
        if left.lo > left.hi { return false; }
        self.insert(r, left);
        true
    }

    /// What holds where the comparison of two of them gave `answer`, or nothing when it cannot.
    fn compared(&mut self, op: CmpOp, x: u32, y: u32, answer: bool) -> bool {
        let (Some(a), Some(b)) = (self.get(x), self.get(y)) else { return true };
        let op = match (op, answer) {
            (op, true) => op,
            (CmpOp::Lt, _) => CmpOp::Ge,
            (CmpOp::Le, _) => CmpOp::Gt,
            (CmpOp::Gt, _) => CmpOp::Le,
            (CmpOp::Ge, _) => CmpOp::Lt,
            (CmpOp::Eq, _) => CmpOp::Ne,
            (CmpOp::Ne, _) => CmpOp::Eq,
        };
        let (below, above) = (|hi| Range::new(i64::MIN, hi), |lo| Range::new(lo, i64::MAX));
        let (left, right) = match op {
            CmpOp::Lt => (below(b.hi - 1), above(a.lo + 1)),
            CmpOp::Le => (below(b.hi), above(a.lo)),
            CmpOp::Gt => (above(b.lo + 1), below(a.hi - 1)),
            CmpOp::Ge => (above(b.lo), below(a.hi)),
            CmpOp::Eq => (b, a),
            CmpOp::Ne => return a.lo != a.hi || a != b,
        };
        let (Some(a), Some(b)) = (a.meet(left), b.meet(right)) else { return false };
        self.insert(x, a);
        self.insert(y, b);
        true
    }
}

/// The integer a constant is.
pub(super) fn constant(value: &Const) -> Option<i64> {
    match value {
        Const::Num(n) if n.fract() == 0.0 && n.abs() <= EXACT as f64 && (*n != 0.0 || n.is_sign_positive()) => Some(*n as i64),
        _ => None,
    }
}

/// The registers that an instruction sets to a constant that is no such number.
pub(super) fn odd(code: &[Inst]) -> BTreeSet<u32> {
    code.iter().filter_map(|i| match &i.op {
        Op::Const { dst, value } if constant(value).is_none() => Some(*dst as u32),
        _ => None,
    }).collect()
}

/// The integer in `range` that the double `v` is, or `other` when it is none or -0.
pub(super) fn of(b: &mut FunctionBuilder<'_>, v: Value, range: Range, other: Block) -> Value {
    let i = b.convert(ConvOp::ToSintAny, Type::I64, v);
    let back = b.convert(ConvOp::FromSint, Type::F64, i);
    let [x, y] = [v, back].map(|x| b.convert(ConvOp::Bitcast, Type::I64, x));
    let same = b.icmp(IntCC::Eq, x, y);
    let within = emit::within(b, i, range.lo, range.hi);
    let fits = b.binary(Bin::Band, same, within);
    b.guard(fits, other);
    i
}

/// The operands of an arithmetic operation, when both are such numbers.
pub(super) fn operands(whole: &Whole, x: u32, y: &Rhs) -> Option<(Range, Range)> {
    Some((whole.get(x)?, match y {
        Rhs::Reg(r) => whole.get(*r)?,
        Rhs::Const(k) => { let k = constant(k)?; Range::new(k, k) }
    }))
}

/// Where the exact result of an operation on integers lies, before anything checks that it is within [`EXACT`]. None
/// when it can be no integer, or -0, or more than a machine integer has.
fn exactly(op: Arith, x: Range, y: Range) -> Option<Range> {
    Some(match op {
        Arith::Add => Range::new(x.lo + y.lo, x.hi + y.hi),
        Arith::Sub => Range::new(x.lo - y.hi, x.hi - y.lo),
        Arith::Mul => {
            let zero = |a: Range, b: Range| a.lo <= 0 && a.hi >= 0 && b.lo < 0;
            if zero(x, y) || zero(y, x) { return None; }
            let ends = [(x.lo, y.lo), (x.lo, y.hi), (x.hi, y.lo), (x.hi, y.hi)];
            let products: Option<Vec<i64>> = ends.into_iter().map(|(a, b)| a.checked_mul(b)).collect();
            let products = products?;
            Range::new(*products.iter().min()?, *products.iter().max()?)
        }
        // Every way to round a quotient gives the same rest here.
        Arith::Mod if x.lo >= 0 && y.lo > 0 => Range::new(0, x.hi.min(y.hi - 1)),
        _ => return None,
    })
}

/// Where the word that a bitwise operation makes lies.
fn word(op: Arith, x: Option<Range>, y: Option<Range>) -> Range {
    let plain = |r: Option<Range>| r.filter(|r| r.plain_word());
    let count = y.filter(|y| y.lo == y.hi && (0..32).contains(&y.lo)).map(|y| y.lo);
    match (op, plain(x), plain(y), count) {
        (Arith::And, Some(x), Some(y), _) => Range::new(0, x.hi.min(y.hi)),
        (Arith::And, Some(k), ..) | (Arith::And, _, Some(k), _) => Range::new(0, k.hi),
        (Arith::Or, Some(x), Some(y), _) if y.hi == 0 => x,
        (Arith::Or | Arith::Xor, Some(x), Some(y), _) => Range::new(0, (x.hi.max(y.hi) as u64 + 1).next_power_of_two() as i64 - 1),
        (Arith::Shr, _, _, Some(n)) => Range::new(i64::from(i32::MIN) >> n, i64::from(u32::MAX) >> n),
        (Arith::UShr, _, _, Some(n)) => Range::new(0, i64::from(u32::MAX) >> n),
        (Arith::UShr, ..) => Range::new(0, i64::from(u32::MAX)),
        _ => Range::WORD,
    }
}

/// The register that the operation leaves such a number in, when it does, and where the exact result lies. What lies
/// beyond [`EXACT`] is checked for.
pub(super) fn made(act: &Act, whole: &Whole) -> Option<(u32, Range)> {
    Some(match act {
        Act::Set(r, value) => { let k = constant(value)?; (*r, Range::new(k, k)) }
        Act::Copy(a, b) => (*a, whole.get(*b)?),
        Act::Step(a, b, by) => (*a, exactly(Arith::Add, whole.get(*b)?, Range::new(i64::from(*by), i64::from(*by)))?),
        Act::Arith(op, a, x, y) if op.number().is_none() => {
            let right = match y { Rhs::Reg(r) => whole.get(*r), Rhs::Const(k) => constant(k).map(|k| Range::new(k, k)) };
            (*a, word(*op, whole.get(*x), right))
        }
        Act::Arith(op, a, x, y) => {
            let (x, y) = operands(whole, *x, y)?;
            (*a, exactly(*op, x, y)?)
        }
        Act::Library { dst, id: Intrinsic::BitCountLeadingZeros32, .. } => (*dst, Range::new(0, 32)),
        Act::Invert(a, _) | Act::Library { dst: a, id: Intrinsic::MultiplyInt32, .. } => (*a, Range::WORD),
        _ => return None,
    })
}

/// What is left of a result that was checked.
pub(super) fn checked((r, range): (u32, Range)) -> Option<(u32, Range)> { Some((r, range.meet(Range::ALL)?)) }

/// Solve what holds before each node. `step` gives what holds behind a node on the way to another one, or nothing when
/// that way is never taken. `back` tells which ways a loop repeats on.
pub(super) fn solve<N: Ord + Copy>(
    start: N, edges: &[(N, N)], back: impl Fn(N, N) -> bool, step: impl Fn(N, N, &Whole) -> Option<Whole>,
) -> BTreeMap<N, Whole> {
    let (mut out, mut into): (BTreeMap<N, BTreeSet<N>>, BTreeMap<N, BTreeSet<N>>) = Default::default();
    for &(from, to) in edges {
        out.entry(from).or_default().insert(to);
        into.entry(to).or_default().insert(from);
    }
    let mut found = BTreeMap::from([(start, Whole::default())]);
    let mut work = BTreeSet::from([start]);
    while let Some(from) = work.pop_first() {
        for &to in out.get(&from).into_iter().flatten().filter(|to| **to != start) {
            let Some(next) = step(from, to, &found[&from]) else { continue };
            let Some(old) = found.get_mut(&to) else { found.insert(to, next); work.insert(to); continue };
            let before = old.clone();
            old.0.retain(|r, range| {
                let Some(more) = next.get(*r) else { return false };
                let both = range.join(more);
                *range = if back(from, to) { both.widened(*range) } else { both };
                true
            });
            if *old != before { work.insert(to); }
        }
    }
    // What was widened too far shrinks to what the ways into a node really bring.
    for _ in 0..2 {
        for (&to, ways) in into.iter().filter(|(to, _)| **to != start) {
            let mut ways = ways.iter().filter_map(|from| step(*from, to, found.get(from)?));
            let Some(mut all) = ways.next() else { continue };
            for next in ways {
                all.0.retain(|r, range| next.get(*r).map(|more| *range = range.join(more)).is_some());
            }
            let old = found.get_mut(&to).unwrap();
            for (r, range) in &mut old.0 {
                if let Some(less) = all.get(*r).and_then(|less| less.meet(*range)) { *range = less; }
            }
        }
    }
    found
}

/// How often [`solve_checking`] looks for more.
const MOST_ROUNDS: usize = 8;

/// [`solve`], where a way that brings no integer into a node does not always take it from there: when every way that is
/// `usual` brings one, and `may` agrees, the node has it, and code checks for it on the other ways.
pub(super) fn solve_checking<N: Ord + Copy>(
    start: N, edges: &[(N, N)], back: impl Fn(N, N) -> bool, usual: impl Fn(N, N) -> bool, may: impl Fn(N, u32) -> bool,
    step: impl Fn(N, N, &Whole) -> Option<Whole>,
) -> BTreeMap<N, Whole> {
    let mut into: BTreeMap<N, Vec<N>> = BTreeMap::new();
    for &(from, to) in edges.iter().filter(|(from, to)| usual(*from, *to)) { into.entry(to).or_default().push(from); }
    let checking: BTreeSet<N> = edges.iter().filter(|(from, to)| !usual(*from, *to)).map(|&(_, to)| to).collect();
    into.retain(|to, _| checking.contains(to));
    let mut assumed: BTreeMap<N, Whole> = BTreeMap::new();
    let mut banned: BTreeSet<(N, u32)> = BTreeSet::new();
    for round in 0.. {
        let found = solve(start, edges, &back, |from, to, before| {
            let mut whole = step(from, to, before)?;
            for (&r, &range) in assumed.get(&to).iter().flat_map(|w| &w.0) { whole.0.entry(r).or_insert(range); }
            Some(whole)
        });
        let mut more = false;
        // The usual ways are not looked at: what one of them does not bring after all cannot stay.
        for (&to, whole) in &mut assumed {
            for from in &into[&to] {
                let Some(brought) = found.get(from).and_then(|before| step(*from, to, before)) else { continue };
                whole.retain(|r| {
                    let stays = brought.contains(r);
                    if !stays { banned.insert((to, *r)); more = true; }
                    stays
                });
            }
        }
        if round < MOST_ROUNDS && !more {
            for (&to, ways) in &into {
                let Some(here) = found.get(&to) else { continue };
                let mut ways = ways.iter().filter_map(|&from| step(from, to, found.get(&from)?));
                let Some(mut all) = ways.next() else { continue };
                all.retain(|r| !here.contains(r) && !banned.contains(&(to, *r)) && may(to, *r));
                for next in ways {
                    all.0.retain(|r, range| next.get(*r).map(|more| *range = range.join(more)).is_some());
                }
                more |= !all.is_empty();
                for range in all.0.values_mut() { *range = range.roomy(); }
                if !all.is_empty() { assumed.entry(to).or_default().0.extend(all.0); }
            }
        }
        if !more { return found; }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(r: u32, n: f64) -> Act { Act::Set(r, Const::Num(n)) }

    #[test]
    fn only_exact_integers_that_are_not_minus_zero_count() {
        let of = |n: f64| constant(&Const::Num(n));
        assert_eq!([0.0, 5.0, -3.0, 9007199254740992.0].map(of), [Some(0), Some(5), Some(-3), Some(EXACT)]);
        for n in [-0.0, 0.5, f64::NAN, f64::INFINITY, 9007199254740994.0] { assert_eq!(of(n), None, "{n}"); }
    }

    #[test]
    fn results_lie_where_their_operands_put_them() {
        let mut whole = Whole::default();
        whole.insert(1, Range::new(0, 9));
        whole.insert(2, Range::new(-4, 5));
        whole.insert(6, Range::ALL);
        let arith = |op, x, y| made(&Act::Arith(op, 3, x, Rhs::Reg(y)), &whole).map(|(r, range)| { assert_eq!(r, 3); (range.lo, range.hi) });
        let by = |op, x, k: f64| made(&Act::Arith(op, 3, x, Rhs::Const(Const::Num(k))), &whole).map(|(_, range)| (range.lo, range.hi));
        assert_eq!(made(&Act::Step(3, 1, 1), &whole), Some((3, Range::new(1, 10))));
        assert_eq!(made(&Act::Step(3, 4, 1), &whole), None);
        assert_eq!((arith(Arith::Add, 1, 2), arith(Arith::Sub, 1, 2)), (Some((-4, 14)), Some((-5, 13))));
        assert_eq!((by(Arith::Add, 1, 0.5), arith(Arith::Add, 1, 4)), (None, None));
        assert_eq!(by(Arith::Add, 6, 1.0), Some((1 - EXACT, EXACT + 1)));
        // A product can be -0, and more than a machine integer has.
        assert_eq!((arith(Arith::Mul, 1, 1), by(Arith::Mul, 1, 40.0)), (Some((0, 81)), Some((0, 360))));
        assert_eq!((arith(Arith::Mul, 1, 2), by(Arith::Mul, 1, -1.0), by(Arith::Mul, 2, 3.0)), (None, None, Some((-12, 15))));
        assert_eq!((arith(Arith::Mul, 6, 6), by(Arith::Mul, 6, 512.0)), (None, Some((-512 * EXACT, 512 * EXACT))));
        assert_eq!((by(Arith::Mod, 1, 4.0), by(Arith::Mod, 2, 4.0), by(Arith::Mod, 1, 0.0), arith(Arith::Mod, 1, 2)), (Some((0, 3)), None, None, None));
        assert_eq!((by(Arith::Div, 1, 1.0), by(Arith::Pow, 1, 1.0)), (None, None));
        // The operands of these need not be integers.
        for op in [Arith::Xor, Arith::Or, Arith::And, Arith::Shl, Arith::Shr] { assert_eq!(arith(op, 5, 4), Some((Range::WORD.lo, Range::WORD.hi))); }
        assert_eq!((by(Arith::And, 5, 255.0), by(Arith::UShr, 5, 28.0), by(Arith::Or, 1, 0.0), by(Arith::Or, 1, 16.0)),
            (Some((0, 255)), Some((0, 15)), Some((0, 9)), Some((0, 31))));
        assert_eq!(made(&Act::Invert(3, 4), &whole), Some((3, Range::WORD)));
    }

    /// `0: i = 0; 1: s = 0; 2: n = 30; 3: if !(i < n) goto 7; 4: s = s + i; 5: i += 1; 6: goto 3; 7: return`
    #[test]
    fn a_bound_of_a_loop_is_a_bound_of_its_counter() {
        let code = [number(1, 0.0), number(2, 0.0), number(3, 30.0), Act::IfCmp { op: CmpOp::Lt, x: 1, y: 3, when: false, to: 7 },
            Act::Arith(Arith::Add, 2, 2, Rhs::Reg(1)), Act::Step(1, 1, 1), Act::Goto(3), Act::Return(Some(2))];
        let edges: Vec<(usize, usize)> = (0..7).map(|n| (n, if n == 6 { 3 } else { n + 1 })).chain([(3, 7)]).collect();
        let found = solve(0, &edges, |from, to| to <= from, |from, to, before| {
            let mut whole = before.clone();
            whole.after(&code[from], made(&code[from], before).and_then(checked));
            if let Act::IfCmp { op, x, y, when, to: taken } = &code[from] {
                if !whole.compared(*op, *x, *y, (to == *taken) == *when) { return None; }
            }
            Some(whole)
        });
        assert!(found[&0].is_empty());
        assert_eq!([3, 4, 6, 7].map(|n| found[&n].get(1).unwrap()), [Range::new(0, 30), Range::new(0, 29), Range::new(1, 30), Range::new(30, 30)]);
        assert_eq!(found[&7].get(2), Some(Range::new(0, EXACT)));
    }

    #[test]
    fn a_loop_that_makes_something_else_of_a_number_keeps_none() {
        let code = [number(1, 0.0), Act::Arith(Arith::Add, 1, 1, Rhs::Const(Const::Num(0.5))), Act::Goto(1)];
        let found = solve(0, &[(0, 1), (1, 2), (2, 1)], |from, to| to <= from, |from, _, before| {
            let mut whole = before.clone();
            whole.after(&code[from], made(&code[from], before).and_then(checked));
            Some(whole)
        });
        assert!(found[&1].is_empty() && found[&2].is_empty());
    }

    /// `0: goto 1 or 3; 1: a = 5; 2: goto 4; 3: a = ?; 4: b = a + 1; 5: goto 0; 6: return`, where 3 is a detour, and
    /// `b` is nothing before the loop at 0 but an integer after each turn.
    #[test]
    fn a_way_that_is_not_usual_is_checked_and_takes_nothing_from_the_others() {
        let code = [Act::Goto(0), number(1, 5.0), Act::Goto(4), number(1, 0.5), Act::Step(2, 1, 1), Act::Goto(0), Act::Return(None)];
        let edges = [(6, 0), (0, 1), (1, 2), (2, 4), (0, 3), (3, 4), (4, 5), (5, 0)];
        let step = |from: usize, _: usize, before: &Whole| {
            let mut whole = before.clone();
            whole.after(&code[from], made(&code[from], before).and_then(checked));
            Some(whole)
        };
        let back = |from: usize, to: usize| to <= from && from != 6;
        let plain = solve(6, &edges, back, step);
        assert!(plain[&4].is_empty() && plain[&0].is_empty());
        let usual = |from: usize, to: usize| if to == 0 { back(from, to) } else { from != 3 };
        let found = solve_checking(6, &edges, back, usual, |_, _| true, step);
        let word = i64::from(u32::MAX);
        assert_eq!((found[&4].get(1), found[&5].get(2)), (Some(Range::new(0, word)), Some(Range::new(1, word + 1))));
        assert_eq!((found[&0].get(2), found[&3].get(2)), (Some(Range::new(0, word + 1)), Some(Range::new(0, word + 1))));
        let found = solve_checking(6, &edges, back, usual, |to, _| to != 0, step);
        assert_eq!((found[&4].get(1), found[&0].get(2)), (Some(Range::new(0, word)), None));
    }

    #[test]
    fn a_comparison_that_cannot_be_ends_the_way() {
        let of = |a: (i64, i64), b: (i64, i64)| { let mut w = Whole::default(); w.insert(1, Range::new(a.0, a.1)); w.insert(2, Range::new(b.0, b.1)); w };
        let mut whole = of((0, 9), (5, 7));
        assert!(whole.compared(CmpOp::Lt, 1, 2, false));
        assert_eq!((whole.get(1), whole.get(2)), (Some(Range::new(5, 9)), Some(Range::new(5, 7))));
        assert!(whole.compared(CmpOp::Eq, 1, 2, true));
        assert_eq!(whole.get(1), Some(Range::new(5, 7)));
        assert!(!of((0, 4), (5, 7)).compared(CmpOp::Ge, 1, 2, true));
        assert!(!of((4, 4), (4, 4)).compared(CmpOp::Ne, 1, 2, true));
        assert!(of((4, 4), (4, 4)).compared(CmpOp::Ne, 1, 2, false));
    }

    #[test]
    fn a_test_of_an_integer_tells_whether_it_is_zero() {
        let test = |when, to| Act::If { test: 1, when, to };
        // Behind `if r goto 9`, where the next instruction is 4.
        let behind = |(lo, hi), act: Act, to, rules| {
            let mut whole = Whole::default();
            whole.insert(1, Range::new(lo, hi));
            whole.passes(&act, 4, to, rules).then(|| whole.get(1).unwrap())
        };
        let zero = Rules::FALSY_ZERO;
        assert_eq!(behind((0, 9), test(true, 9), 9, zero), Some(Range::new(1, 9)));
        assert_eq!(behind((0, 9), test(true, 9), 4, zero), Some(Range::new(0, 0)));
        assert_eq!(behind((-3, 0), test(false, 9), 4, zero), Some(Range::new(-3, -1)));
        assert_eq!(behind((-3, 7), test(false, 9), 4, zero), Some(Range::new(-3, 7)));
        assert_eq!((behind((1, 9), test(true, 9), 4, zero), behind((0, 0), test(true, 9), 9, zero)), (None, None));
        // Every number counts as true otherwise, and a test that leads to the same place both ways tells nothing.
        assert_eq!(behind((0, 9), test(true, 9), 9, Rules::default()), Some(Range::new(0, 9)));
        assert_eq!(behind((0, 0), test(true, 4), 4, zero), Some(Range::new(0, 0)));
    }
}
