//! Integers held in F64 values: an expression over converted integers whose results all stay
//! within 53 bits rounds nowhere, so what tests, compares or converts it back can use integer
//! arithmetic. The expression itself stays; what nothing uses any more goes with DCE.
use super::Facts;
use crate::ir::*;
use crate::opt::{const_of, signed_float_condition, Constants};

/// Every integer from its negative up to this one is an F64.
const EXACT: i64 = 1 << 53;
/// How deep expressions are looked into.
const DEPTH: u32 = 8;

/// What an F64 that is an integer can be.
#[derive(Clone, Copy)]
struct Whole {
    lo: i64,
    hi: i64,
    /// It may be negative zero.
    minus: bool,
}

impl Whole {
    fn new(lo: i64, hi: i64, minus: bool) -> Option<Whole> {
        (lo >= -EXACT && hi <= EXACT).then_some(Whole { lo, hi, minus })
    }

    fn zero(self) -> bool {
        self.lo <= 0 && self.hi >= 0
    }

    fn natural(self) -> bool {
        self.lo >= 0 && !self.minus
    }
}

/// What became of an instruction.
pub(super) enum Change {
    /// Its result is that value.
    Same(Value),
    /// It was replaced in place.
    Edited,
}

fn made(f: &Function, v: Value) -> Option<&InstData> {
    match f.values[f.resolve(v).index()].def {
        ValueDef::Result(i, 0) => Some(f.inst(i)),
        _ => None,
    }
}

fn literal(f: &Function, v: Value) -> Option<Whole> {
    let x = f64::from_bits(const_of(f, v).filter(|_| f.value_type(v) == Type::F64)?);
    (x.fract() == 0.0 && x.abs() <= EXACT as f64).then(|| Whole { lo: x as i64, hi: x as i64, minus: x == 0.0 && x.is_sign_negative() })
}

/// The constant that `v` is, when [`BinaryOp::Frem`] divides by it.
fn divisor(f: &Function, v: Value) -> Option<i64> {
    literal(f, v).map(|k| k.lo).filter(|k| (1..=BinaryOp::MOST_DIVISOR as i64).contains(k))
}

/// Record what a test of doubles that came out `truth` says of its operands: that one is its own
/// integer part, or the integer it converts to, how far from zero it is at most, or no NaN.
pub(super) fn assume(facts: &mut Facts, f: &Function, cc: FloatCC, [a, b]: [Value; 2], truth: bool) {
    let cc = match cc {
        FloatCC::Ne if !truth => FloatCC::Eq,
        _ if truth => cc,
        _ => return,
    };
    let (a, b) = (f.resolve(a), f.resolve(b));
    if cc != FloatCC::Ne {
        facts.ordered.extend([a, b]);
        for x in [a, b] {
            if let Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) = made(f, x) {
                facts.ordered.push(f.resolve(arg));
            }
        }
    }
    match cc {
        FloatCC::Eq => {
            for (x, y) in [(a, b), (b, a)] {
                match made(f, y) {
                    Some(&InstData::Unary { op: UnaryOp::Trunc | UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Nearest, arg })
                        if f.resolve(arg) == x =>
                    {
                        facts.wholes.push(x);
                    }
                    Some(&InstData::Convert { op: ConvOp::FromSint, arg: int, .. }) => match made(f, int) {
                        Some(&InstData::Convert { op: ConvOp::ToSint | ConvOp::ToSintAny | ConvOp::ToSintSat, to: Type::I64, arg })
                            if f.resolve(arg) == x =>
                        {
                            facts.wholes.push(x);
                            facts.ints.push((x, f.resolve(int)));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        FloatCC::Ne => {}
        _ => {
            let (x, most) = if matches!(cc, FloatCC::Le | FloatCC::Lt) { (a, b) } else { (b, a) };
            if let (Some(&InstData::Unary { op: UnaryOp::Fabs, arg }), Some(most)) = (made(f, x), literal(f, most)) {
                facts.small.push((f.resolve(arg), most.hi));
                // What it was made of is as far from zero, as nothing was rounded.
                if let Some(int) = f.i64_source(arg).filter(|_| most.hi < EXACT) {
                    facts.constrain_signed(int, -most.hi, most.hi);
                }
            }
        }
    }
}

/// Whether the F64 `v` is neither infinite nor a NaN.
fn finite(facts: &Facts, f: &Function, v: Value, depth: u32) -> bool {
    match made(f, v) {
        Some(InstData::F64const { bits }) => f64::from_bits(*bits).is_finite(),
        Some(InstData::Convert { op: ConvOp::FromSint | ConvOp::FromUint, .. }) => true,
        Some(&InstData::Unary { op: UnaryOp::Fneg | UnaryOp::Fabs | UnaryOp::Trunc | UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Nearest, arg }) if depth > 0 => {
            finite(facts, f, arg, depth - 1)
        }
        _ => facts.int_of(f.resolve(v)).is_some(),
    }
}

/// Whether the F64 `v` is no NaN: one that a test found to be none, or what arithmetic makes of such.
pub(super) fn no_nan(facts: &Facts, f: &Function, v: Value, depth: u32) -> bool {
    let v = f.resolve(v);
    if f.value_type(v) != Type::F64 {
        return false;
    }
    if facts.ordered.iter().rev().take(64).any(|&o| o == v) || finite(facts, f, v, depth) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let of = |v: Value| no_nan(facts, f, v, depth - 1);
    let ends = |v: Value| finite(facts, f, v, depth - 1);
    match made(f, v) {
        Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) => {
            let bits = f.resolve(arg);
            facts.ordered.iter().rev().take(64).any(|&o| o == bits)
        }
        Some(&InstData::Unary { op: UnaryOp::Fneg | UnaryOp::Fabs | UnaryOp::Trunc | UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Nearest, arg }) => of(arg),
        // Infinities of different signs have no sum, and zero and an infinity no product.
        Some(&InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] }) => of(a) && of(b) && (ends(a) || ends(b)),
        Some(&InstData::Binary { op: BinaryOp::Fmul, args: [a, b] }) => ends(a) && ends(b),
        Some(&InstData::Select { if_true, if_false, .. }) => of(if_true) && of(if_false),
        _ => false,
    }
}

/// The integers `v` can be, when tests found it to be one.
fn found(facts: &Facts, f: &Function, v: Value) -> Option<Whole> {
    let v = f.resolve(v);
    if !facts.wholes.iter().rev().take(64).any(|x| *x == v) {
        return None;
    }
    let most = facts.small.iter().rev().take(64).filter(|(x, _)| *x == v).map(|&(_, most)| most).min().unwrap_or(i64::MAX);
    let (lo, hi) = facts.int_of(v).map_or((i64::MIN, i64::MAX), |x| facts.bounds(f, x));
    let (lo, hi) = (lo.max(-most), hi.min(most));
    Whole::new(lo, hi, lo <= 0 && hi >= 0)
}

/// The least and greatest integer `v` can be, when it is always one.
pub(super) fn ends(facts: &Facts, f: &Function, v: Value) -> Option<(i64, i64)> {
    whole(facts, f, v, DEPTH).map(|x| (x.lo, x.hi))
}

/// Whether [`Fresh::int`] has the integer of `v`, which is [`whole`], without converting a double.
fn at_hand(facts: &Facts, f: &Function, v: Value, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    if facts.int_of(f.resolve(v)).is_some() {
        return true;
    }
    if found(facts, f, v).is_some() {
        return false;
    }
    let of = |v: Value| at_hand(facts, f, v, depth - 1);
    match *made(f, v).expect("a whole value has a definition") {
        InstData::Unary { arg, .. } => of(arg),
        // (A divisor that is no constant is converted.)
        InstData::Binary { op: BinaryOp::Fcopysign | BinaryOp::Frem, args: [a, _] } => of(a),
        InstData::Binary { args: [a, b], .. } => of(a) && of(b),
        InstData::Select { if_true, if_false, .. } => of(if_true) && of(if_false),
        _ => true,
    }
}

/// The integers `v` can be, when it is always one.
fn whole(facts: &Facts, f: &Function, v: Value, depth: u32) -> Option<Whole> {
    if depth == 0 || f.value_type(v) != Type::F64 {
        return None;
    }
    made_whole(facts, f, v, depth).or_else(|| found(facts, f, v))
}

/// [`whole`] by the definition of `v`.
fn made_whole(facts: &Facts, f: &Function, v: Value, depth: u32) -> Option<Whole> {
    let of = |v: Value| whole(facts, f, v, depth - 1);
    match *made(f, v)? {
        InstData::F64const { .. } => literal(f, v),
        InstData::Convert { op: ConvOp::FromSint, arg, .. } => {
            let (lo, hi) = facts.bounds(f, arg);
            Whole::new(lo, hi, false)
        }
        InstData::Convert { op: ConvOp::FromUint, arg, .. } => {
            let r = facts.get(f, arg);
            (r.hi <= EXACT as u64).then_some(Whole { lo: r.lo as i64, hi: r.hi as i64, minus: false })
        }
        InstData::Unary { op, arg } => {
            let x = of(arg)?;
            match op {
                UnaryOp::Trunc | UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Nearest => Some(x),
                UnaryOp::Fneg => Some(Whole { lo: -x.hi, hi: -x.lo, minus: x.zero() }),
                UnaryOp::Fabs => {
                    let least = if x.zero() { 0 } else { x.lo.abs().min(x.hi.abs()) };
                    Some(Whole { lo: least, hi: x.lo.abs().max(x.hi.abs()), minus: false })
                }
                _ => None,
            }
        }
        InstData::Binary { op: BinaryOp::Frem, args: [a, b] } => {
            let (x, most) = (of(a)?, divisor(f, b).unwrap_or(BinaryOp::MOST_DIVISOR as i64) - 1);
            Some(Whole { lo: x.lo.min(0).max(-most), hi: x.hi.max(0).min(most), minus: x.minus || x.lo < 0 })
        }
        InstData::Binary { op, args: [a, b] } => {
            let (x, y) = (of(a)?, of(b)?);
            match op {
                BinaryOp::Fadd => Whole::new(x.lo + y.lo, x.hi + y.hi, x.minus && y.minus),
                BinaryOp::Fsub => Whole::new(x.lo - y.hi, x.hi - y.lo, x.minus),
                BinaryOp::Fmul => {
                    let ends = [(x.lo, y.lo), (x.lo, y.hi), (x.hi, y.lo), (x.hi, y.hi)].map(|(a, b)| i128::from(a) * i128::from(b));
                    let lo = i64::try_from(*ends.iter().min()?).ok()?;
                    let hi = i64::try_from(*ends.iter().max()?).ok()?;
                    let minus = x.minus || y.minus || (x.zero() && y.lo < 0) || (y.zero() && x.lo < 0);
                    Whole::new(lo, hi, minus)
                }
                BinaryOp::Fmin => Some(Whole { lo: x.lo.min(y.lo), hi: x.hi.min(y.hi), minus: x.minus || y.minus }),
                BinaryOp::Fmax => Some(Whole { lo: x.lo.max(y.lo), hi: x.hi.max(y.hi), minus: x.minus || y.minus }),
                BinaryOp::Fcopysign if x.natural() && y.natural() => Some(x),
                // A remainder has the sign of what was divided already, unless it is zero.
                BinaryOp::Fcopysign if remainder_of(facts, f, a, b) => Some(Whole { minus: x.zero(), ..x }),
                _ => None,
            }
        }
        InstData::Select { if_true, if_false, .. } => {
            let (x, y) = (of(if_true)?, of(if_false)?);
            Some(Whole { lo: x.lo.min(y.lo), hi: x.hi.max(y.hi), minus: x.minus || y.minus })
        }
        _ => None,
    }
}

/// Whether `r` is a converted remainder of the integer `n` is.
fn remainder_of(facts: &Facts, f: &Function, r: Value, n: Value) -> bool {
    let Some(&InstData::Convert { op: ConvOp::FromSint, arg, .. }) = made(f, r) else { return false };
    let Some(&InstData::Binary { op: BinaryOp::Srem, args: [of, _] }) = made(f, arg) else { return false };
    facts.int_of(f.resolve(n)).is_some_and(|x| f.resolve(x) == f.resolve(of))
}

/// The number whose bits one of `a` and `b` is, when the other is the bits of what its low 32 bits as an
/// integer are, with the least and greatest that it can be. It is an integer at hand, and no negative zero.
fn narrow_of(f: &Function, facts: &Facts, a: Value, b: Value) -> Option<(Value, i64, i64)> {
    let of_bits = |v: Value| match made(f, v) {
        Some(&InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg }) => Some(f.resolve(arg)),
        _ => None,
    };
    let (a, b) = (of_bits(a)?, of_bits(b)?);
    [(a, b), (b, a)].into_iter().find_map(|(back, n)| {
        let low = f.exact_i32_source(back)?;
        let same = match *made(f, low)? {
            InstData::Convert { op: ConvOp::ToSintAny, arg, .. } => f.resolve(arg) == n,
            InstData::Convert { op: ConvOp::Wrap, arg, .. } => facts.int_of(n).is_some_and(|x| f.resolve(x) == f.resolve(arg)),
            _ => false,
        };
        let x = whole(facts, f, n, DEPTH).filter(|x| same && !x.minus && at_hand(facts, f, n, DEPTH))?;
        Some((n, x.lo, x.hi))
    })
}

/// New instructions, to go before the one looked at.
struct Fresh<'a> {
    facts: &'a mut Facts,
    constants: &'a mut Constants,
    insts: Vec<Inst>,
}

impl Fresh<'_> {
    fn push(&mut self, f: &mut Function, data: InstData) -> Value {
        let i = f.make_inst(data);
        self.insts.push(i);
        self.facts.define(f, i);
        f.results(i)[0]
    }

    fn literal(&mut self, f: &mut Function, ty: Type, n: i64) -> Value {
        let bits = if ty == Type::I32 { u64::from(n as u32) } else { n as u64 };
        let v = self.constants.get(f, ty, bits);
        self.facts.literal(f, v, bits);
        v
    }

    /// The remainder of the I64 `x`, by the constant `by`, which is above zero.
    fn remainder(&mut self, f: &mut Function, x: Value, by: i64) -> Value {
        let binary = |op, a, b| InstData::Binary { op, args: [a, b] };
        let (lo, hi) = self.facts.bounds(f, x);
        if lo >= 0 && hi <= i32::MAX.into() && by <= i32::MAX.into() && !(by as u64).is_power_of_two() {
            return self.short_division(f, BinaryOp::Urem, x, by);
        }
        let by = self.literal(f, Type::I64, by);
        self.push(f, binary(if lo >= 0 { BinaryOp::Urem } else { BinaryOp::Srem }, x, by))
    }

    /// The remainder of the I64 `x`, which is not below zero, by the F64 `by`: what [`BinaryOp::Frem`] gives. It
    /// can run where that one can, so whatever `by` is, the division is by another number than zero.
    fn remainder_by(&mut self, f: &mut Function, x: Value, by: Value) -> Value {
        let by = self.push(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: by });
        let zero = self.literal(f, Type::I64, 0);
        let none = self.push(f, InstData::IntCmp { cc: IntCC::Eq, args: [by, zero] });
        let none = self.push(f, InstData::Convert { op: ConvOp::Uext, to: Type::I64, arg: none });
        let by = self.push(f, InstData::Binary { op: BinaryOp::Bor, args: [by, none] });
        if self.facts.bounds(f, x).1 > i32::MAX.into() {
            return self.push(f, InstData::Binary { op: BinaryOp::Urem, args: [x, by] });
        }
        // A larger divisor leaves all of `x`, as this one does.
        let most = self.literal(f, Type::I64, 1 << 31);
        let less = self.push(f, InstData::IntCmp { cc: IntCC::Ult, args: [by, most] });
        let by = self.push(f, InstData::Select { cond: less, if_true: by, if_false: most });
        let by = self.push(f, InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: by });
        self.divide_short(f, BinaryOp::Urem, x, by)
    }

    /// `op`, an unsigned division, of an I64 `x` that has 31 bits, which costs less in 32 bits.
    fn short_division(&mut self, f: &mut Function, op: BinaryOp, x: Value, by: i64) -> Value {
        let by = self.literal(f, Type::I32, by);
        self.divide_short(f, op, x, by)
    }

    fn divide_short(&mut self, f: &mut Function, op: BinaryOp, x: Value, by: Value) -> Value {
        let x = self.push(f, InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: x });
        let r = self.push(f, InstData::Binary { op, args: [x, by] });
        self.push(f, InstData::Convert { op: ConvOp::Uext, to: Type::I64, arg: r })
    }

    /// `v`, which is [`whole`], as an I64.
    fn int(&mut self, f: &mut Function, v: Value) -> Value {
        let v = f.resolve(v);
        if let Some(x) = self.facts.int_of(v) {
            return f.resolve(x);
        }
        if let Some(n) = literal(f, v) {
            return self.literal(f, Type::I64, n.lo);
        }
        if found(self.facts, f, v).is_some() {
            let x = self.push(f, InstData::Convert { op: ConvOp::ToSint, to: Type::I64, arg: v });
            self.facts.ints.push((v, x));
            return x;
        }
        let binary = |op, a, b| InstData::Binary { op, args: [a, b] };
        let x = match made(f, v).expect("a whole value has a definition").clone() {
            InstData::Convert { op, arg, .. } => {
                if f.value_type(arg) == Type::I64 {
                    f.resolve(arg)
                } else {
                    let op = if op == ConvOp::FromSint { ConvOp::Sext } else { ConvOp::Uext };
                    self.push(f, InstData::Convert { op, to: Type::I64, arg })
                }
            }
            InstData::Unary { op, arg } => {
                let x = self.int(f, arg);
                if op == UnaryOp::Fneg || (op == UnaryOp::Fabs && self.facts.bounds(f, x).0 < 0) {
                    let zero = self.literal(f, Type::I64, 0);
                    let minus = self.push(f, binary(BinaryOp::Isub, zero, x));
                    if op == UnaryOp::Fneg {
                        minus
                    } else {
                        let below = self.push(f, InstData::IntCmp { cc: IntCC::Slt, args: [x, zero] });
                        self.push(f, InstData::Select { cond: below, if_true: minus, if_false: x })
                    }
                } else {
                    x
                }
            }
            InstData::Binary { op, args: [a, b] } => {
                let x = self.int(f, a);
                if op == BinaryOp::Fcopysign {
                    return x;
                }
                if op == BinaryOp::Frem {
                    let r = match divisor(f, b) {
                        Some(by) => self.remainder(f, x, by),
                        None => self.remainder_by(f, x, b),
                    };
                    self.facts.ints.push((v, r));
                    return r;
                }
                let y = self.int(f, b);
                match op {
                    BinaryOp::Fadd => self.push(f, binary(BinaryOp::Iadd, x, y)),
                    BinaryOp::Fsub => self.push(f, binary(BinaryOp::Isub, x, y)),
                    BinaryOp::Fmul => self.push(f, binary(BinaryOp::Imul, x, y)),
                    _ => {
                        let cc = if op == BinaryOp::Fmin { IntCC::Slt } else { IntCC::Sgt };
                        let first = self.push(f, InstData::IntCmp { cc, args: [x, y] });
                        self.push(f, InstData::Select { cond: first, if_true: x, if_false: y })
                    }
                }
            }
            InstData::Select { cond, if_true, if_false } => {
                let (if_true, if_false) = (self.int(f, if_true), self.int(f, if_false));
                self.push(f, InstData::Select { cond, if_true, if_false })
            }
            _ => unreachable!("not whole"),
        };
        self.facts.ints.push((v, x));
        x
    }
}

/// Use integers for `inst` where its operands are; with the instructions it then needs before it.
pub(super) fn rewrite(f: &mut Function, facts: &mut Facts, constants: &mut Constants, inst: Inst) -> Option<(Change, Vec<Inst>)> {
    match *f.inst(inst) {
        InstData::Convert { op: op @ (ConvOp::ToSint | ConvOp::ToSintAny | ConvOp::ToSintSat | ConvOp::ToSintWhole | ConvOp::ToInt32Modulo), to, arg } => {
            let x = whole(facts, f, arg, DEPTH)?;
            if op == ConvOp::ToInt32Modulo {
                if !at_hand(facts, f, arg, DEPTH) {
                    return None;
                }
            } else if to == Type::I32 && op != ConvOp::ToSintWhole && (x.lo < i32::MIN.into() || x.hi > i32::MAX.into()) {
                return None;
            }
            let arg = f.resolve(arg);
            if to == Type::I64 && facts.int_of(arg).is_none() && found(facts, f, arg).is_some() {
                facts.ints.push((arg, f.results(inst)[0]));
                return None;
            }
            let mut fresh = Fresh { facts, constants, insts: Vec::new() };
            let mut v = fresh.int(f, arg);
            if to == Type::I32 {
                v = fresh.push(f, InstData::Convert { op: ConvOp::Wrap, to, arg: v });
            }
            Some((Change::Same(v), fresh.insts))
        }
        InstData::FloatCmp { cc, args: [a, b] } => {
            let ([a, b], known) = ([f.resolve(a), f.resolve(b)], |v: Value| whole(facts, f, v, DEPTH).is_some());
            if a == b && (known(a) || no_nan(facts, f, a, DEPTH)) {
                let holds = matches!(cc, FloatCC::Eq | FloatCC::Le | FloatCC::Ge);
                f.insts[inst.index()] = InstData::Iconst { ty: Type::I32, imm: holds.into() };
                return Some((Change::Edited, Vec::new()));
            }
            let of = |v: Value| known(v) && at_hand(facts, f, v, DEPTH);
            // Rounding keeps the order, so any I64 compares with a constant as its F64 does.
            let any = |v: Value, c: Value| f.i64_source(v).is_some() && literal(f, c).is_some_and(|n| n.lo.abs() < EXACT);
            if !(of(a) && of(b)) && !any(a, b) && !any(b, a) {
                // Zeros of either sign compare alike.
                let plain = [a, b].map(|v| match made(f, v) {
                    Some(&InstData::Binary { op: BinaryOp::Fcopysign, args: [x, _] }) if known(v) => f.resolve(x),
                    _ => v,
                });
                if plain == [a, b] {
                    return None;
                }
                f.insts[inst.index()] = InstData::FloatCmp { cc, args: plain };
                return Some((Change::Edited, Vec::new()));
            }
            let mut fresh = Fresh { facts, constants, insts: Vec::new() };
            let args = [a, b].map(|v| match f.i64_source(v) {
                Some(x) => x,
                None => fresh.int(f, v),
            });
            let insts = fresh.insts;
            f.insts[inst.index()] = InstData::IntCmp { cc: signed_float_condition(cc), args };
            Some((Change::Edited, insts))
        }
        // Whether a number is one of 32 bits, by the bits of what converting it there and back gives.
        InstData::IntCmp { cc: cc @ (IntCC::Eq | IntCC::Ne), args: [a, b] } if narrow_of(f, facts, a, b).is_some() => {
            let (n, lo, hi) = narrow_of(f, facts, a, b)?;
            let (least, greatest) = (i64::from(i32::MIN), i64::from(i32::MAX));
            if lo >= least && hi <= greatest {
                f.insts[inst.index()] = InstData::Iconst { ty: Type::I32, imm: (cc == IntCC::Eq).into() };
                return Some((Change::Edited, Vec::new()));
            }
            let mut fresh = Fresh { facts, constants, insts: Vec::new() };
            let x = fresh.int(f, n);
            let (up, size) = (fresh.literal(f, Type::I64, -least), fresh.literal(f, Type::I64, 1 << 32));
            let from = fresh.push(f, InstData::Binary { op: BinaryOp::Iadd, args: [x, up] });
            let insts = fresh.insts;
            f.insts[inst.index()] = InstData::IntCmp { cc: if cc == IntCC::Eq { IntCC::Ult } else { IntCC::Uge }, args: [from, size] };
            Some((Change::Edited, insts))
        }
        // The bits of an integer against those of something else.
        InstData::IntCmp { cc: cc @ (IntCC::Eq | IntCC::Ne), args: [a, b] } if !facts.wholes.is_empty() && f.value_type(a) == Type::I64 => {
            let (word, bits) = match (const_of(f, a), const_of(f, b)) {
                (None, Some(bits)) => (f.resolve(a), bits),
                (Some(bits), None) => (f.resolve(b), bits),
                _ => return None,
            };
            let x = facts.wholes.iter().rev().take(64).find_map(|&x| match made(f, x) {
                Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) if f.resolve(arg) == word => found(facts, f, x),
                _ => None,
            })?;
            let y = f64::from_bits(bits);
            if y.fract() == 0.0 && y >= x.lo as f64 && y <= x.hi as f64 {
                return None;
            }
            f.insts[inst.index()] = InstData::Iconst { ty: Type::I32, imm: (cc == IntCC::Ne).into() };
            Some((Change::Edited, Vec::new()))
        }
        InstData::Unary { op: UnaryOp::Trunc | UnaryOp::Floor | UnaryOp::Ceil | UnaryOp::Nearest, arg } => {
            whole(facts, f, arg, DEPTH)?;
            Some((Change::Same(arg), Vec::new()))
        }
        InstData::Unary { op: UnaryOp::Fabs, arg } => {
            let natural = f.i64_source(arg).is_some_and(|x| facts.bounds(f, x).0 >= 0) || whole(facts, f, arg, DEPTH)?.natural();
            natural.then(|| (Change::Same(arg), Vec::new()))
        }
        InstData::Binary { op: BinaryOp::Fcopysign, args: [a, b] } => {
            let both = whole(facts, f, a, DEPTH)?.natural() && whole(facts, f, b, DEPTH)?.natural();
            both.then(|| (Change::Same(a), Vec::new()))
        }
        InstData::Binary { op: BinaryOp::Fsub, args: [a, b] } if f.resolve(a) == f.resolve(b) => {
            whole(facts, f, a, DEPTH)?;
            f.insts[inst.index()] = InstData::F64const { bits: 0 };
            Some((Change::Edited, Vec::new()))
        }
        InstData::Binary { op: BinaryOp::Frem, args: [a, _] } => {
            let v = f.results(inst)[0];
            whole(facts, f, v, DEPTH).filter(|x| !x.minus && at_hand(facts, f, a, DEPTH))?;
            let mut fresh = Fresh { facts, constants, insts: Vec::new() };
            let arg = fresh.int(f, v);
            let insts = fresh.insts;
            f.insts[inst.index()] = InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg };
            Some((Change::Edited, insts))
        }
        InstData::Binary { op: op @ (BinaryOp::Srem | BinaryOp::Sdiv | BinaryOp::Urem | BinaryOp::Udiv), args: [a, b] }
            if f.value_type(a) == Type::I64 =>
        {
            let d = const_of(f, b).filter(|d| (2..=i32::MAX as u64).contains(d) && !d.is_power_of_two())?;
            let (lo, hi) = facts.bounds(f, a);
            if lo < 0 || hi > i32::MAX.into() {
                return None;
            }
            let op = if matches!(op, BinaryOp::Srem | BinaryOp::Urem) { BinaryOp::Urem } else { BinaryOp::Udiv };
            let mut fresh = Fresh { facts, constants, insts: Vec::new() };
            let r = fresh.short_division(f, op, a, d as i64);
            Some((Change::Same(r), fresh.insts))
        }
        _ => None,
    }
}
