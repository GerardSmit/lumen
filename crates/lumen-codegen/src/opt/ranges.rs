//! Forward integer facts over the dominator tree. Definitions have one
//! interval and known bits. Assumptions made on a unique edge or after a
//! successful trap check are undone on leaving the dominated subtree.
use super::{const_data, incoming_condition, remove_in_order, Constants};
use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;

mod floats;

/// What an integer may be, without a sign: an interval, and the bits known.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Range {
    lo: u64,
    hi: u64,
    zero: u64,
    one: u64,
}

impl Range {
    fn new(lo: u64, hi: u64) -> Self {
        debug_assert!(lo <= hi);
        // Equal prefix of all possible values, including the upper 32 zeros of I32.
        let same = u64::MAX
            .checked_shl(64 - (lo ^ hi).leading_zeros())
            .unwrap_or(0);
        Self {
            lo,
            hi,
            zero: !lo & same,
            one: lo & same,
        }
    }

    fn bits(zero: u64, one: u64) -> Self {
        Self {
            lo: one,
            hi: !zero,
            zero,
            one,
        }
    }

    pub(super) fn exact(n: u64) -> Self {
        Self::new(n, n)
    }

    /// Any value of the type `ty`.
    pub(super) fn any(ty: Type) -> Self {
        Self::new(0, eval::norm(ty, u64::MAX))
    }

    pub(super) fn value(self) -> Option<u64> {
        (self.lo == self.hi).then_some(self.lo)
    }

    fn narrow(self, lo: u64, hi: u64) -> Self {
        let (lo, hi) = (self.lo.max(lo), self.hi.min(hi));
        if lo > hi {
            return self;
        } // Contradictory assumptions on an infeasible edge.
        let mut r = Self::new(lo, hi);
        r.zero |= self.zero;
        r.one |= self.one;
        if r.zero & r.one != 0 {
            return self;
        }
        r
    }

    fn merge(self, other: Self) -> Self {
        Self {
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
            zero: self.zero & other.zero,
            one: self.one & other.one,
        }
    }

    /// Map signed order to unsigned order by toggling the sign bit. A range
    /// crossing the sign boundary conservatively occupies the full domain.
    fn ordered(self, sign: u64, max: u64) -> (u64, u64) {
        let (lo, hi) = (self.lo ^ sign, self.hi ^ sign);
        if lo <= hi {
            (lo, hi)
        } else {
            (0, max)
        }
    }
}

/// Whether every `a` compares with every `b` alike, and how. They are of the type `ty`.
pub(super) fn told(cc: IntCC, ty: Type, a: Range, b: Range) -> Option<bool> {
    use IntCC::*;
    let mask = eval::norm(ty, u64::MAX);
    let sign = sign_bit(cc, mask);
    let ((lo, hi), (min, max)) = (a.ordered(sign, mask), b.ordered(sign, mask));
    if lo == hi && min == max {
        return Some(eval::icmp(cc, ty, a.lo, b.lo) != 0);
    }
    let distinct = hi < min || max < lo || (a.one & b.zero) | (a.zero & b.one) != 0;
    Some(match cc {
        Eq | Ne if distinct => cc == Ne,
        Ult | Slt if hi < min || lo >= max => hi < min,
        Ule | Sle if hi <= min || lo > max => hi <= min,
        Ugt | Sgt if lo > max || hi <= min => lo > max,
        Uge | Sge if lo >= max || hi < min => lo >= max,
        _ => return None,
    })
}

/// The range of the integer that the pure instruction `data` gives, of the type `ty`: `range` has those of its
/// operands, `compare` what is known of a comparison.
pub(super) fn made_by(f: &Function, data: &InstData, ty: Type, range: &dyn Fn(Value) -> Range, compare: &dyn Fn(IntCC, Value, Value) -> Option<bool>) -> Option<Range> {
    use BinaryOp::*;
    let mask = eval::norm(ty, u64::MAX);
    let boolean = Range::new(0, 1);
    Some(match *data {
        InstData::Iconst { imm, .. } => Range::exact(eval::iconst(ty, imm)),
        InstData::IntCmp { cc, args: [a, b] } => compare(cc, a, b).map_or(boolean, |v| Range::exact(v as u64)),
        InstData::FloatCmp { .. } => boolean,
        InstData::Unary {
            op: UnaryOp::Eqz,
            arg,
        } => {
            let x = range(arg);
            if x.lo > 0 {
                Range::exact(0)
            } else if x.hi == 0 {
                Range::exact(1)
            } else {
                boolean
            }
        }
        InstData::Unary {
            op: UnaryOp::Clz | UnaryOp::Ctz | UnaryOp::Popcnt,
            arg,
        } => Range::new(0, f.value_type(arg).bits() as u64),
        InstData::Convert {
            op: ConvOp::Uext,
            arg,
            ..
        } => range(arg),
        InstData::Convert {
            op: ConvOp::Sext,
            arg,
            ..
        } if range(arg).hi <= i32::MAX as u64 => range(arg),
        InstData::Convert {
            op: ConvOp::Wrap,
            arg,
            ..
        } => {
            let x = range(arg);
            Range::bits(x.zero | !mask, x.one & mask)
        }
        InstData::Select {
            cond,
            if_true,
            if_false,
        } => {
            let c = range(cond);
            if c.lo > 0 {
                range(if_true)
            } else if c.hi == 0 {
                range(if_false)
            } else {
                range(if_true).merge(range(if_false))
            }
        }
        InstData::Binary { op, args: [a, b] } => {
            let (x, y) = (range(a), range(b));
            match op {
                Band => Range::bits(x.zero | y.zero, x.one & y.one),
                Bor => Range::bits(x.zero & y.zero, x.one | y.one),
                Bxor => Range::bits(
                    x.zero & y.zero | x.one & y.one,
                    x.one & y.zero | x.zero & y.one,
                ),
                Ishl | Ushr => {
                    let shift = y.value()? as u32 & (ty.bits() - 1);
                    if op == Ishl {
                        Range::bits(
                            !mask | (x.zero << shift) | ((1u64 << shift) - 1),
                            (x.one << shift) & mask,
                        )
                    } else {
                        Range::bits(!(mask >> shift) | (x.zero >> shift), x.one >> shift)
                    }
                }
                Iadd if x.hi <= mask - y.hi => Range::new(x.lo + y.lo, x.hi + y.hi),
                Iadd if x.lo > mask - y.lo => Range::new(x.lo.wrapping_add(y.lo) & mask, x.hi.wrapping_add(y.hi) & mask),
                Isub if x.lo >= y.hi => Range::new(x.lo - y.hi, x.hi - y.lo),
                Imul if x.hi.checked_mul(y.hi)? <= mask => Range::new(x.lo * y.lo, x.hi * y.hi),
                Srem if y.lo > 0 && x.hi.max(y.hi) <= mask >> 1 => Range::new(0, x.hi.min(y.hi - 1)),
                Urem if y.lo > 0 => Range::new(0, x.hi.min(y.hi - 1)),
                Urem => Range::new(0, x.hi),
                Udiv if y.lo > 0 => Range::new(x.lo / y.hi, x.hi / y.lo),
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn sign_bit(cc: IntCC, mask: u64) -> u64 {
    match cc {
        IntCC::Slt | IntCC::Sle | IntCC::Sgt | IntCC::Sge => (mask >> 1) + 1,
        _ => 0,
    }
}

/// Comparisons of the same two operands in the same order.
fn implied(known: IntCC, want: IntCC) -> Option<bool> {
    use IntCC::*;
    let implies = |test| {
        known == test
            || matches!(
                (known, test),
                (Ult, Ule | Ne)
                    | (Ugt, Uge | Ne)
                    | (Slt, Sle | Ne)
                    | (Sgt, Sge | Ne)
                    | (Eq, Sle | Sge | Ule | Uge)
            )
    };
    if implies(want) {
        Some(true)
    } else if implies(want.inverse()) {
        Some(false)
    } else {
        None
    }
}

/// A single interval in the ordering used by `cc`. Signed order becomes
/// unsigned order by flipping the sign bit. Exclude impossible intervals
/// instead of wrapping at the limits of the type.
fn interval(cc: IntCC, c: u64, mask: u64) -> Option<(u64, u64)> {
    use IntCC::*;
    let k = c ^ sign_bit(cc, mask);
    match cc {
        Eq => Some((k, k)),
        Ult | Slt if k > 0 => Some((0, k - 1)),
        Ule | Sle => Some((0, k)),
        Ugt | Sgt if k < mask => Some((k + 1, mask)),
        Uge | Sge => Some((k, mask)),
        _ => None,
    }
}

/// Check the most recent dominating fact during value numbering. This
/// covers adjacent guards without allocating a range for every SSA value.
pub(super) fn adjacent(
    f: &Function,
    cond: Value,
    taken: bool,
    want: IntCC,
    a: Value,
    b: Value,
) -> Option<bool> {
    let ValueDef::Result(i, 0) = f.values[cond.index()].def else {
        return None;
    };
    let InstData::IntCmp { cc, args: [l, r] } = *f.inst(i) else {
        return None;
    };
    let known = if taken { cc } else { cc.inverse() };
    if (a, b) == (l, r) {
        return implied(known, want);
    }
    if (a, b) == (r, l) {
        return implied(known.swap(), want);
    }
    let (known, left, want, right) = if l == a {
        (known, r, want, b)
    } else if r == a {
        (known.swap(), l, want, b)
    } else if l == b {
        (known, r, want.swap(), a)
    } else if r == b {
        (known.swap(), l, want.swap(), a)
    } else {
        return None;
    };
    let mask = eval::norm(f.value_type(a), u64::MAX);
    if sign_bit(known, mask) != sign_bit(want, mask) {
        return None;
    }
    let (lo, hi) = interval(known, super::const_of(f, left)?, mask)?;
    let (min, max) = interval(want, super::const_of(f, right)?, mask)?;
    if min <= lo && hi <= max {
        Some(true)
    } else if hi < min || max < lo {
        Some(false)
    } else {
        None
    }
}

/// The least and the greatest value of `ty` as a signed integer.
fn signed_ends(ty: Type) -> (i64, i64) {
    if ty == Type::I32 { (i32::MIN.into(), i32::MAX.into()) } else { (i64::MIN, i64::MAX) }
}

struct Facts {
    values: Vec<Range>,
    /// The same in signed order, where a range across zero stays one.
    signed: Vec<(i64, i64)>,
    undo: Vec<(Value, Range, (i64, i64))>,
    comparisons: Vec<(Value, IntCC, Value)>,
    /// F64 values that are integers, with the I64 of the same value.
    ints: Vec<(Value, Value)>,
    /// F64 values a test found to be integers, or infinite.
    wholes: Vec<Value>,
    /// F64 values a test found to be at most this far from zero.
    small: Vec<(Value, i64)>,
    /// F64 values a test found to be no NaN, and their bits as I64.
    ordered: Vec<Value>,
}

/// The unsigned intervals a word is in, both on one side of the sign.
type Halves = [(u64, u64); 2];

/// What [`Facts`] held on entering a block.
struct Mark {
    undo: usize,
    comparisons: usize,
    ints: usize,
    wholes: usize,
    small: usize,
    ordered: usize,
}

impl Facts {
    fn get(&self, f: &Function, v: Value) -> Range {
        self.values[f.resolve(v).index()]
    }

    /// What `v` can be as a signed integer of its type.
    fn bounds(&self, f: &Function, v: Value) -> (i64, i64) {
        let v = f.resolve(v);
        let (known, r) = (self.signed[v.index()], self.values[v.index()]);
        let small = f.value_type(v) == Type::I32;
        let top = if small { i32::MAX as u64 } else { i64::MAX as u64 };
        if r.hi > top && r.lo <= top {
            return known;
        }
        let of = |n: u64| if small { n as u32 as i32 as i64 } else { n as i64 };
        let (lo, hi) = (known.0.max(of(r.lo)), known.1.min(of(r.hi)));
        if lo <= hi { (lo, hi) } else { known }
    }

    /// Where the bits of a double that is no NaN are, or what is left of them.
    fn halves(&self, f: &Function, v: Value) -> Option<Halves> {
        const SIGN: u64 = 1 << 63;
        let most = f64::INFINITY.to_bits();
        if f.value_type(v) != Type::I64 {
            return None;
        }
        let is = |v: Value| {
            let v = f.resolve(v);
            let made_of = match f.values[v.index()].def {
                ValueDef::Result(i, 0) => match *f.inst(i) {
                    InstData::Convert { op: ConvOp::Bitcast, arg, .. } => Some(arg),
                    _ => None,
                },
                _ => None,
            };
            self.ordered.iter().rev().take(64).any(|&o| o == v) || made_of.is_some_and(|x| floats::no_nan(self, f, x, 2))
        };
        let all = [(0, most), (SIGN, SIGN | most)];
        if is(v) {
            return Some(all);
        }
        let ValueDef::Result(i, 0) = f.values[f.resolve(v).index()].def else { return None };
        let InstData::Binary { op, args: [x, y] } = *f.inst(i) else { return None };
        if !is(x) {
            return None;
        }
        match (op, super::const_of(f, y)) {
            (BinaryOp::Iadd, _) if f.resolve(x) == f.resolve(y) => Some([(0, most << 1); 2]),
            (BinaryOp::Ushr, Some(by)) => Some(all.map(|(lo, hi)| (lo >> (by & 63), hi >> (by & 63)))),
            // The upper bits alone keep the order.
            (BinaryOp::Band, Some(m)) if m != 0 && m == u64::MAX << m.trailing_zeros() => Some(all.map(|(lo, hi)| (lo & m, hi & m))),
            _ => None,
        }
    }

    /// `v cc c` where [`Facts::halves`] tells.
    fn compare_halves(&self, f: &Function, cc: IntCC, v: Value, c: u64) -> Option<bool> {
        use IntCC::*;
        let sign = sign_bit(cc, u64::MAX);
        let c = c ^ sign;
        // A number, with one NaN for any other.
        let nan = super::usual_nan(f, f.resolve(v)).map(|(_, nan)| nan);
        let all = match nan {
            Some(_) => {
                let most = f64::INFINITY.to_bits();
                [(0, most), (1 << 63, 1 << 63 | most)]
            }
            None => self.halves(f, v)?,
        };
        let tell = |(lo, hi): (u64, u64)| {
            let (lo, hi) = (lo ^ sign, hi ^ sign);
            match cc {
                Eq | Ne => (c < lo || c > hi).then_some(cc == Ne),
                Ult | Slt => (hi < c || lo >= c).then_some(hi < c),
                Ule | Sle => (hi <= c || lo > c).then_some(hi <= c),
                Ugt | Sgt => (lo > c || hi <= c).then_some(lo > c),
                Uge | Sge => (lo >= c || hi < c).then_some(lo >= c),
            }
        };
        let [a, b] = all.map(tell);
        a.filter(|_| a == b && nan.is_none_or(|n| tell((n, n)) == a))
    }

    /// Whether some bits of a word, `v`, cannot be the constant `c`: no word from there to where all its other
    /// bits are set can be the one they are of.
    fn never_masked(&self, f: &Function, v: Value, c: Value) -> bool {
        let Some(c) = super::const_of(f, c) else { return false };
        let ValueDef::Result(i, 0) = f.values[v.index()].def else { return false };
        let InstData::Binary { op: BinaryOp::Band, args: [x, m] } = *f.inst(i) else { return false };
        let Some(m) = super::const_of(f, m) else { return false };
        let most = c | (!m & eval::norm(f.value_type(x), u64::MAX));
        let r = self.get(f, x);
        let apart = |(lo, hi): (u64, u64)| most < lo || hi < c;
        c & !m != 0 || apart((r.lo, r.hi)) || self.halves(f, x).is_some_and(|all| all.into_iter().all(apart))
    }

    fn int_of(&self, v: Value) -> Option<Value> {
        self.ints.iter().rev().take(64).find(|(of, _)| *of == v).map(|&(_, x)| x)
    }

    fn grow(&mut self, f: &Function) {
        for v in &f.values[self.values.len()..] {
            // Nothing is known of a vector.
            let top = if v.ty == Type::V128 { u64::MAX } else { eval::norm(v.ty, u64::MAX) };
            self.values.push(Range::new(0, top));
            self.signed.push(signed_ends(v.ty));
        }
    }

    /// Record what the result of `inst` can be.
    fn define(&mut self, f: &Function, inst: Inst) {
        self.grow(f);
        let &[out] = f.results(inst) else { return };
        let ty = f.value_type(out);
        if !ty.is_int() {
            return;
        }
        let ends = self.signed_result(f, inst, ty).unwrap_or_else(|| signed_ends(ty));
        let mut r = self.result(f, inst, ty).unwrap_or_else(|| Range::new(0, eval::norm(ty, u64::MAX)));
        if ends.0 >= 0 {
            r = r.narrow(ends.0 as u64, ends.1 as u64);
        }
        self.values[out.index()] = r;
        self.signed[out.index()] = ends;
    }

    /// Record what the parameters of `b`, which is no loop's header, can be: any of what the ways into it pass.
    fn meet(&mut self, f: &Function, cfg: &Cfg, b: Block) {
        let calls = || cfg.preds[b.index()].iter().filter_map(|&p| f.terminator(p)).flat_map(|t| f.inst(t).successors()).filter(|c| c.block == b);
        for (k, &v) in f.blocks[b.index()].params.iter().enumerate().filter(|(_, &v)| f.value_type(v).is_int()) {
            let all = calls().map(|c| {
                let a = f.resolve(c.args[k]);
                (self.get(f, a), self.bounds(f, a))
            });
            if let Some((r, ends)) = all.reduce(|(r, x), (s, y)| (r.merge(s), (x.0.min(y.0), x.1.max(y.1)))) {
                self.values[v.index()] = r;
                self.signed[v.index()] = ends;
            }
        }
    }

    fn literal(&mut self, f: &Function, v: Value, bits: u64) {
        self.grow(f);
        self.values[v.index()] = Range::exact(bits);
        self.signed[v.index()] = signed_ends(f.value_type(v));
    }

    fn constrain(&mut self, v: Value, lo: u64, hi: u64) {
        let old = self.values[v.index()];
        let new = old.narrow(lo, hi);
        if new != old {
            self.undo.push((v, old, self.signed[v.index()]));
            self.values[v.index()] = new;
        }
    }

    fn constrain_signed(&mut self, v: Value, lo: i64, hi: i64) {
        let old = self.signed[v.index()];
        let new = (old.0.max(lo), old.1.min(hi));
        if new.0 > new.1 || new == old {
            return;
        }
        let r = self.values[v.index()];
        self.undo.push((v, r, old));
        self.signed[v.index()] = new;
        if new.0 >= 0 {
            self.values[v.index()] = r.narrow(new.0 as u64, new.1 as u64);
        }
    }

    /// `x cc y` holds, both of one type.
    fn order(&mut self, f: &Function, x: Value, cc: IntCC, y: Value) {
        use IntCC::*;
        let ((x_lo, x_hi), (y_lo, y_hi)) = (self.bounds(f, x), self.bounds(f, y));
        for (v, cc, lo, hi) in [(x, cc, y_lo, y_hi), (y, cc.swap(), x_lo, x_hi)] {
            let (lo, hi) = match cc {
                Eq => (lo, hi),
                Slt => (i64::MIN, hi.saturating_sub(1)),
                Sle => (i64::MIN, hi),
                Sgt => (lo.saturating_add(1), i64::MAX),
                Sge => (lo, i64::MAX),
                _ => continue,
            };
            self.constrain_signed(v, lo, hi);
        }
        // `z - k` below a constant, unsigned: `z` is in an interval from `k`.
        let (Ult | Ule, Some(most)) = (cc, super::const_of(f, y)) else { return };
        let Ok(most) = i64::try_from(most.saturating_sub(u64::from(cc == Ult))) else { return };
        if let Some((z, from)) = offset(f, x) {
            if let Some(to) = from.checked_add(most) {
                self.constrain_signed(z, from, to);
            }
        }
    }

    fn assume(&mut self, f: &Function, cond: Value, truth: bool) {
        use IntCC::*;
        let cond = f.resolve(cond);
        if truth {
            self.constrain(cond, 1, u32::MAX as u64);
        } else {
            self.constrain(cond, 0, 0);
        }
        let ValueDef::Result(i, 0) = f.values[cond.index()].def else {
            return;
        };
        let (mut cc, a, b) = match *f.inst(i) {
            InstData::IntCmp { cc, args: [a, b] } => (cc, a, b),
            InstData::FloatCmp { cc, args } => {
                floats::assume(self, f, cc, args, truth);
                return;
            }
            // Of two truth values both hold, or neither does.
            InstData::Binary { op, args: [a, b] } => {
                let both = truth && op == BinaryOp::Band && self.get(f, a).hi <= 1 && self.get(f, b).hi <= 1;
                if both || (!truth && op == BinaryOp::Bor) {
                    self.assume(f, a, truth);
                    self.assume(f, b, truth);
                }
                return;
            }
            _ => return,
        };
        if !truth {
            cc = cc.inverse();
        }
        let (a, b) = (f.resolve(a), f.resolve(b));
        let mask = eval::norm(f.value_type(a), u64::MAX);
        let sign = sign_bit(cc, mask);
        self.comparisons.push((a, cc, b));
        self.order(f, a, cc, b);
        for (x, op, y) in [(a, cc, b), (b, cc.swap(), a)] {
            let xr = self.values[x.index()];
            let yr = self.values[y.index()];
            let (lo, hi) = xr.ordered(sign, mask);
            let (min, max) = yr.ordered(sign, mask);
            let (lo, hi) = match op {
                Eq => (lo.max(min), hi.min(max)),
                Ne if min == max && min == lo => (lo.saturating_add(1), hi),
                Ne if min == max && min == hi => (lo, hi.saturating_sub(1)),
                Ne => continue,
                Slt | Ult => (lo, hi.min(max.saturating_sub(1))),
                Sle | Ule => (lo, hi.min(max)),
                Sgt | Ugt => (lo.max(min.saturating_add(1)), hi),
                Sge | Uge => (lo.max(min), hi),
            };
            if lo <= hi && lo ^ sign <= hi ^ sign {
                self.constrain(x, lo ^ sign, hi ^ sign);
            }
        }
    }

    fn compare(&self, f: &Function, cc: IntCC, a: Value, b: Value) -> Option<bool> {
        use IntCC::*;
        let (a, b) = (f.resolve(a), f.resolve(b));
        let split = match (super::const_of(f, a), super::const_of(f, b)) {
            (None, Some(c)) => self.compare_halves(f, cc, a, c),
            (Some(c), None) => self.compare_halves(f, cc.swap(), b, c),
            _ => None,
        };
        if split.is_some() {
            return split;
        }
        if let (Eq | Ne, true) = (cc, self.never_masked(f, a, b)) {
            return Some(cc == Ne);
        }
        let ((x_lo, x_hi), (y_lo, y_hi)) = (self.bounds(f, a), self.bounds(f, b));
        let (below, above) = (x_hi < y_lo, x_lo > y_hi);
        match cc {
            Eq | Ne if below || above => return Some(cc == Ne),
            Slt if below || x_lo >= y_hi => return Some(below),
            Sgt if above || x_hi <= y_lo => return Some(above),
            Sle if x_hi <= y_lo || above => return Some(!above),
            Sge if x_lo >= y_hi || below => return Some(!below),
            _ => {}
        }
        let ty = f.value_type(a);
        let mask = eval::norm(ty, u64::MAX);
        let (x, y) = (self.values[a.index()], self.values[b.index()]);
        if a == b {
            return Some(eval::icmp(cc, ty, x.lo, x.lo) != 0);
        }
        if let Some(truth) = told(cc, ty, x, y) {
            return Some(truth);
        }
        // A dynamic length is still the same SSA value. Signed and
        // unsigned ordering coincide when the signs are known equal.
        let sign_bit = (mask >> 1) + 1;
        let same_sign = (x.zero & y.zero | x.one & y.one) & sign_bit != 0;
        let normalize = |op| match op {
            Slt if same_sign => Ult,
            Sle if same_sign => Ule,
            Sgt if same_sign => Ugt,
            Sge if same_sign => Uge,
            _ => op,
        };
        for &(l, op, r) in self.comparisons.iter().rev().take(16) {
            let op = if (a, b) == (l, r) {
                op
            } else if (a, b) == (r, l) {
                op.swap()
            } else {
                continue;
            };
            if let Some(truth) = implied(normalize(op), normalize(cc)) {
                return Some(truth);
            }
        }
        None
    }

    /// [`Facts::result`] in signed order.
    fn signed_result(&self, f: &Function, inst: Inst, ty: Type) -> Option<(i64, i64)> {
        use BinaryOp::*;
        let of = |v| self.bounds(f, v);
        let (least, most) = signed_ends(ty);
        let r = match *f.inst(inst) {
            InstData::Load { kind, .. } if kind.is_signed() && kind.bytes() < 8 => {
                let top = 1i64 << (kind.bytes() * 8 - 1);
                (-top, top - 1)
            }
            InstData::Convert { op: ConvOp::Sext, arg, .. } => of(arg),
            InstData::Convert { op: ConvOp::Uext, arg, .. } => {
                let r = self.get(f, arg);
                (r.lo as i64, r.hi as i64)
            }
            InstData::Convert { op: ConvOp::Wrap, arg, .. } => of(arg),
            InstData::Convert { op: ConvOp::ToSint | ConvOp::ToSintAny | ConvOp::ToSintSat | ConvOp::ToSintWhole, arg, .. } => floats::ends(self, f, arg)?,
            InstData::Select { cond, if_true, if_false } => {
                let (a, b) = (of(if_true), of(if_false));
                let test = match f.values[f.resolve(cond).index()].def {
                    ValueDef::Result(i, 0) => match *f.inst(i) {
                        InstData::IntCmp { cc, args } if args.map(|v| f.resolve(v)) == [if_true, if_false].map(|v| f.resolve(v)) => Some(cc),
                        _ => None,
                    },
                    _ => None,
                };
                match test {
                    Some(IntCC::Slt | IntCC::Sle) => (a.0.min(b.0), a.1.min(b.1)),
                    Some(IntCC::Sgt | IntCC::Sge) => (a.0.max(b.0), a.1.max(b.1)),
                    _ => (a.0.min(b.0), a.1.max(b.1)),
                }
            }
            InstData::Binary { op, args: [a, b] } => {
                let (x, y) = (of(a), of(b));
                match op {
                    Iadd => (x.0.checked_add(y.0)?, x.1.checked_add(y.1)?),
                    Isub => (x.0.checked_sub(y.1)?, x.1.checked_sub(y.0)?),
                    Imul => {
                        let ends = [x.0.checked_mul(y.0)?, x.0.checked_mul(y.1)?, x.1.checked_mul(y.0)?, x.1.checked_mul(y.1)?];
                        (*ends.iter().min()?, *ends.iter().max()?)
                    }
                    Srem if y.0 > 0 => (if x.0 >= 0 { 0 } else { 1 - y.1 }, if x.1 <= 0 { 0 } else { x.1.min(y.1 - 1) }),
                    Sdiv if y.0 > 0 && y.0 == y.1 => (x.0 / y.0, x.1 / y.0),
                    Sshr if y.0 == y.1 => {
                        let by = y.0 as u32 & (ty.bits() - 1);
                        (x.0 >> by, x.1 >> by)
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        (r.0 >= least && r.1 <= most).then_some(r)
    }

    fn result(&self, f: &Function, inst: Inst, ty: Type) -> Option<Range> {
        let range = |v| self.get(f, v);
        if let InstData::Load { kind, .. } = *f.inst(inst) {
            if let Some(max) = f.mem_flags(inst).length_max(kind) {
                return Some(Range::new(0, max));
            }
            if !kind.is_signed() && kind.bytes() < 8 {
                return Some(Range::new(0, (1u64 << (kind.bytes() * 8)) - 1));
            }
        }
        made_by(f, f.inst(inst), ty, &range, &|cc, a, b| self.compare(f, cc, a, b))
    }
}

/// The least or the greatest value the parameter `iv` of a loop header has: what it starts with,
/// when every way round adds a constant that never wraps on the way.
fn one_way(f: &Function, cfg: &Cfg, facts: &Facts, h: Block, k: usize) -> Option<(i64, i64)> {
    let iv = f.blocks[h.index()].params[k];
    let ends = signed_ends(f.value_type(iv));
    let mut start: Option<(i64, i64)> = None;
    let mut up: Option<bool> = None;
    for &p in &cfg.preds[h.index()] {
        for call in f.inst(f.terminator(p)?).successors().iter().filter(|c| c.block == h) {
            let arg = f.resolve(call.args[k]);
            if arg == iv {
                continue;
            }
            if !cfg.dominates(h, p) {
                let (lo, hi) = facts.bounds(f, arg);
                start = Some(start.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
                continue;
            }
            let ValueDef::Result(i, 0) = f.values[arg.index()].def else { return None };
            let (by, x) = match *f.inst(i) {
                InstData::Binary { op: BinaryOp::Iadd, args: [x, c] } => (super::const_of(f, c)?, x),
                InstData::Binary { op: BinaryOp::Isub, args: [x, c] } => (super::const_of(f, c)?.wrapping_neg(), x),
                _ => return None,
            };
            let by = if f.value_type(iv) == Type::I32 { i64::from(by as u32 as i32) } else { by as i64 };
            if f.resolve(x) != iv || by == 0 || up.is_some_and(|up| up != (by > 0)) {
                return None;
            }
            up = Some(by > 0);
            if !tested(f, cfg, h, p, iv, arg, by, ends) {
                return None;
            }
        }
    }
    let (lo, hi) = start?;
    Some(if up? { (lo, ends.1) } else { (ends.0, hi) })
}

/// Whether a test between the header `h` and the latch `p` shows that `next = iv + by` does not
/// wrap.
#[allow(clippy::too_many_arguments)]
fn tested(f: &Function, cfg: &Cfg, h: Block, p: Block, iv: Value, next: Value, by: i64, ends: (i64, i64)) -> bool {
    let mut b = p;
    for _ in 0..64 {
        if b == h {
            break;
        }
        if let Some((x, (lo, hi))) = incoming_condition(f, cfg, b).and_then(|(cond, taken)| limits(f, cond, taken, [iv, next], ends)) {
            // What wrapped is within one step of the other end.
            let safe = match (x == iv, by > 0) {
                (true, true) => hi <= ends.1 - by,
                (true, false) => lo >= ends.0 - by,
                (false, true) => lo >= ends.0 + by,
                (false, false) => hi <= ends.1 + by,
            };
            if safe {
                return true;
            }
        }
        let Some(up) = cfg.idom[b.index()] else { break };
        b = up;
    }
    false
}

/// The one of `of` that `cond` (`taken` or not) tests, with what it can be then.
fn limits(f: &Function, cond: Value, taken: bool, of: [Value; 2], ends: (i64, i64)) -> Option<(Value, (i64, i64))> {
    use IntCC::*;
    let ValueDef::Result(i, 0) = f.values[f.resolve(cond).index()].def else { return None };
    let (cc, a, b) = match *f.inst(i) {
        InstData::IntCmp { cc, args: [a, b] } => (cc, f.resolve(a), f.resolve(b)),
        // A converted integer is never unordered.
        InstData::FloatCmp { cc, args: [a, b] } => {
            let cc = super::signed_float_condition(cc);
            match (f.i64_source(a), f.i64_source(b)) {
                (Some(a), None) => (cc, a, f.resolve(b)),
                (None, Some(b)) => (cc.swap(), b, f.resolve(a)),
                _ => return None,
            }
        }
        _ => return None,
    };
    let cc = if taken { cc } else { cc.inverse() };
    let literal = |v: Value| {
        let bits = super::const_of(f, v)?;
        match f.value_type(v) {
            Type::I32 => Some(i64::from(bits as u32 as i32)),
            Type::I64 => Some(bits as i64),
            Type::F64 => Some(f64::from_bits(bits)).filter(|x| x.fract() == 0.0 && x.abs() < (1i64 << 53) as f64).map(|x| x as i64),
            _ => None,
        }
    };
    for (x, cc, y) in [(a, cc, b), (b, cc.swap(), a)] {
        if of.contains(&x) {
            let known = literal(y);
            if known.is_none() && !f.value_type(y).is_int() {
                return None;
            }
            let (lo, hi) = (known.unwrap_or(ends.0), known.unwrap_or(ends.1));
            return match cc {
                Eq => Some((x, (lo, hi))),
                Slt => Some((x, (ends.0, hi.checked_sub(1)?))),
                Sle => Some((x, (ends.0, hi))),
                Sgt => Some((x, (lo.checked_add(1)?, ends.1))),
                Sge => Some((x, (lo, ends.1))),
                _ => None,
            };
        }
        if let (Ult | Ule, Some(most)) = (cc, literal(y).filter(|&n| n > 0)) {
            let (z, from) = offset(f, x)?;
            return of.contains(&z).then_some((z, (from, from.checked_add(most - i64::from(cc == Ult))?)));
        }
    }
    None
}

/// `(z, k)` when the I64 `x` is `z - k`.
fn offset(f: &Function, x: Value) -> Option<(Value, i64)> {
    let ValueDef::Result(i, 0) = f.values[x.index()].def else { return None };
    let InstData::Binary { op: op @ (BinaryOp::Iadd | BinaryOp::Isub), args: [z, k] } = *f.inst(i) else { return None };
    let k = super::const_of(f, k).filter(|_| f.value_type(z) == Type::I64)? as i64;
    Some((f.resolve(z), if op == BinaryOp::Isub { k } else { k.checked_neg()? }))
}

/// Fold only at the definition or at the specific guarded use. Never change
/// a dominating expression using an assumption from one of its successors.
pub(super) fn simplify(f: &mut Function, cfg: &Cfg, seeds: &[(Value, u64, u64)]) -> bool {
    let mut facts = Facts { values: Vec::new(), signed: Vec::new(), undo: Vec::new(), comparisons: Vec::new(), ints: Vec::new(), wholes: Vec::new(), small: Vec::new(), ordered: Vec::new() };
    facts.grow(f);
    for &(iv, lo, hi) in seeds {
        facts.values[iv.index()] = Range::new(lo, hi);
    }
    let children = cfg.cached_dom_children();
    let mut constants = Constants::default();
    let mut changed = false;
    let mut removed = Vec::new();
    enum Visit {
        Enter(Block),
        Leave(Mark),
    }
    let mut stack = vec![Visit::Enter(f.entry())];
    while let Some(visit) = stack.pop() {
        let b = match visit {
            Visit::Leave(mark) => {
                for (v, old, signed) in facts.undo.drain(mark.undo..).rev() {
                    facts.values[v.index()] = old;
                    facts.signed[v.index()] = signed;
                }
                facts.comparisons.truncate(mark.comparisons);
                facts.ints.truncate(mark.ints);
                facts.wholes.truncate(mark.wholes);
                facts.small.truncate(mark.small);
                facts.ordered.truncate(mark.ordered);
                continue;
            }
            Visit::Enter(b) => b,
        };
        stack.push(Visit::Leave(Mark {
            undo: facts.undo.len(),
            comparisons: facts.comparisons.len(),
            ints: facts.ints.len(),
            wholes: facts.wholes.len(),
            small: facts.small.len(),
            ordered: facts.ordered.len(),
        }));
        if let Some((cond, taken)) = incoming_condition(f, cfg, b) {
            facts.assume(f, cond, taken);
        }
        if cfg.preds[b.index()].iter().any(|&p| cfg.dominates(b, p)) {
            for k in 0..f.blocks[b.index()].params.len() {
                let iv = f.blocks[b.index()].params[k];
                if !f.value_type(iv).is_int() {
                    continue;
                }
                if let Some((lo, hi)) = one_way(f, cfg, &facts, b, k) {
                    facts.constrain_signed(iv, lo, hi);
                }
            }
        } else {
            facts.meet(f, cfg, b);
        }
        removed.clear();
        let mut k = 0;
        while k < f.blocks[b.index()].insts.len() {
            let inst = f.blocks[b.index()].insts[k];
            k += 1;
            if let Some((change, fresh)) = floats::rewrite(f, &mut facts, &mut constants, inst) {
                let n = fresh.len();
                f.blocks[b.index()].insts.splice(k - 1..k - 1, fresh);
                k += n;
                changed = true;
                if let floats::Change::Same(v) = change {
                    f.replace_uses(f.results(inst)[0], f.resolve(v));
                    removed.push(inst);
                    continue;
                }
            }
            match *f.inst(inst) {
                InstData::Brif { cond, .. } | InstData::TrapIf { cond, .. } => {
                    let test = f.resolve(cond);
                    let domain = facts.get(f, test);
                    let truth = if domain.lo > 0 {
                        Some(true)
                    } else if domain.hi == 0 {
                        Some(false)
                    } else if let ValueDef::Result(c, 0) = f.values[test.index()].def {
                        if let InstData::IntCmp { cc, args: [x, y] } = *f.inst(c) {
                            facts.compare(f, cc, x, y)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(truth) = truth {
                        if super::const_of(f, test).is_none() {
                            let lit = constants.get(f, Type::I32, truth as u64);
                            facts.literal(f, lit, truth as u64);
                            match &mut f.insts[inst.index()] {
                                InstData::Brif { cond, .. } | InstData::TrapIf { cond, .. } => {
                                    *cond = lit
                                }
                                _ => unreachable!(),
                            }
                            changed = true;
                        }
                    } else if matches!(f.inst(inst), InstData::TrapIf { .. }) {
                        facts.assume(f, cond, false);
                    }
                    continue;
                }
                InstData::CheckedBinary { .. } => {
                    facts.values[f.results(inst)[1].index()] = Range::new(0, 1);
                    continue;
                }
                _ => {}
            }
            let [out] = *f.results(inst) else { continue };
            let ty = f.value_type(out);
            if !ty.is_int() {
                continue;
            }
            facts.define(f, inst);
            let r = facts.values[out.index()];
            if let InstData::Convert { op: op @ (ConvOp::Sext | ConvOp::Uext), arg, .. } = *f.inst(inst) {
                let low = match f.values[f.resolve(arg).index()].def {
                    ValueDef::Result(i, 0) => f.inst(i).clone(),
                    _ => InstData::Iconst { ty: Type::I32, imm: 0 },
                };
                let most = if op == ConvOp::Sext { i32::MAX as u64 } else { u32::MAX.into() };
                if let InstData::Convert { op: ConvOp::Wrap, arg: whole, .. } = low {
                    if facts.get(f, whole).hi <= most {
                        f.replace_uses(out, f.resolve(whole));
                        removed.push(inst);
                        changed = true;
                        continue;
                    }
                }
            }
            // The targets have the upper half of a natural number clear already.
            if let InstData::Convert { op: ConvOp::Sext, to, arg } = *f.inst(inst) {
                if facts.get(f, arg).hi <= i32::MAX as u64 {
                    f.insts[inst.index()] = InstData::Convert { op: ConvOp::Uext, to, arg };
                    changed = true;
                }
            }
            if let Some(value) = r.value() {
                if f.inst(inst).is_pure() && !matches!(f.inst(inst), InstData::Iconst { .. }) {
                    f.insts[inst.index()] = const_data(ty, value);
                    changed = true;
                }
            } else if let InstData::Binary {
                op: op @ (BinaryOp::Band | BinaryOp::Bor),
                args: [x, y],
            } = *f.inst(inst)
            {
                for (keep, other) in [(x, y), (y, x)] {
                    let a = facts.get(f, keep);
                    let b = facts.get(f, other);
                    let redundant = if op == BinaryOp::Band {
                        a.zero | b.one == u64::MAX
                    } else {
                        a.one | b.zero == u64::MAX
                    };
                    if redundant {
                        f.replace_uses(out, f.resolve(keep));
                        removed.push(inst);
                        changed = true;
                        break;
                    }
                }
            }
        }
        remove_in_order(&mut f.blocks[b.index()].insts, &removed);
        stack.extend(children[b.index()].iter().rev().copied().map(Visit::Enter));
    }
    constants.insert(f);
    f.resolve_aliases();
    changed
}
