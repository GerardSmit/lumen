//! Forward integer facts over the dominator tree. Definitions have one
//! interval and known bits. Assumptions made on a unique edge or after a
//! successful trap check are undone on leaving the dominated subtree.
use super::{const_data, incoming_condition, remove_in_order, Constants};
use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Range {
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

    fn exact(n: u64) -> Self {
        Self::new(n, n)
    }

    fn value(self) -> Option<u64> {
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

struct Facts {
    values: Vec<Range>,
    undo: Vec<(Value, Range)>,
    comparisons: Vec<(Value, IntCC, Value)>,
}

impl Facts {
    fn get(&self, f: &Function, v: Value) -> Range {
        self.values[f.resolve(v).index()]
    }

    fn constrain(&mut self, v: Value, lo: u64, hi: u64) {
        let old = self.values[v.index()];
        let new = old.narrow(lo, hi);
        if new != old {
            self.undo.push((v, old));
            self.values[v.index()] = new;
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
        let InstData::IntCmp {
            mut cc,
            args: [a, b],
        } = *f.inst(i)
        else {
            return;
        };
        if !truth {
            cc = cc.inverse();
        }
        let (a, b) = (f.resolve(a), f.resolve(b));
        let mask = eval::norm(f.value_type(a), u64::MAX);
        let sign = sign_bit(cc, mask);
        self.comparisons.push((a, cc, b));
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
        let mask = eval::norm(f.value_type(a), u64::MAX);
        let sign = sign_bit(cc, mask);
        let (x, y) = (self.values[a.index()], self.values[b.index()]);
        let (lo, hi) = x.ordered(sign, mask);
        let (min, max) = y.ordered(sign, mask);
        let distinct = hi < min || max < lo || (x.one & y.zero) | (x.zero & y.one) != 0;
        if a == b || lo == hi && min == max {
            return Some(
                eval::icmp(cc, f.value_type(a), x.lo, if a == b { x.lo } else { y.lo }) != 0,
            );
        }
        let answer = match cc {
            Eq | Ne if distinct => cc == Ne,
            Ult | Slt if hi < min || lo >= max => hi < min,
            Ule | Sle if hi <= min || lo > max => hi <= min,
            Ugt | Sgt if lo > max || hi <= min => lo > max,
            Uge | Sge if lo >= max || hi < min => lo >= max,
            _ => {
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
                return None;
            }
        };
        Some(answer)
    }

    fn result(&self, f: &Function, inst: Inst, ty: Type) -> Option<Range> {
        use BinaryOp::*;
        let mask = eval::norm(ty, u64::MAX);
        let range = |v| self.get(f, v);
        let boolean = Range::new(0, 1);
        let r = match *f.inst(inst) {
            InstData::Iconst { imm, .. } => Range::exact(eval::iconst(ty, imm)),
            InstData::Load { kind, .. } if !kind.is_signed() && kind.bytes() < 8 => {
                Range::new(0, (1u64 << (kind.bytes() * 8)) - 1)
            }
            InstData::IntCmp { cc, args: [a, b] } => self
                .compare(f, cc, a, b)
                .map_or(boolean, |v| Range::exact(v as u64)),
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
                    Isub if x.lo >= y.hi => Range::new(x.lo - y.hi, x.hi - y.lo),
                    Imul if x.hi.checked_mul(y.hi)? <= mask => Range::new(x.lo * y.lo, x.hi * y.hi),
                    Urem if y.lo > 0 => Range::new(0, x.hi.min(y.hi - 1)),
                    Udiv if y.lo > 0 => Range::new(x.lo / y.hi, x.hi / y.lo),
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(r)
    }
}

/// Fold only at the definition or at the specific guarded use. Never change
/// a dominating expression using an assumption from one of its successors.
pub(super) fn simplify(f: &mut Function, cfg: &Cfg, seeds: &[(Value, u64, u64)]) -> bool {
    let mut facts = Facts {
        values: f
            .values
            .iter()
            .map(|v| {
                Range::new(
                    0,
                    if v.ty == Type::I32 {
                        u32::MAX as u64
                    } else {
                        u64::MAX
                    },
                )
            })
            .collect(),
        undo: Vec::new(),
        comparisons: Vec::new(),
    };
    for &(iv, lo, hi) in seeds {
        facts.values[iv.index()] = Range::new(lo, hi);
    }
    let children = cfg.cached_dom_children();
    let mut constants = Constants::default();
    let mut changed = false;
    let mut removed = Vec::new();
    enum Visit {
        Enter(Block),
        Leave(usize, usize),
    }
    let mut stack = vec![Visit::Enter(f.entry())];
    while let Some(visit) = stack.pop() {
        let b = match visit {
            Visit::Leave(mark, cmp) => {
                for (v, old) in facts.undo.drain(mark..).rev() {
                    facts.values[v.index()] = old;
                }
                facts.comparisons.truncate(cmp);
                continue;
            }
            Visit::Enter(b) => b,
        };
        stack.push(Visit::Leave(facts.undo.len(), facts.comparisons.len()));
        if let Some((cond, taken)) = incoming_condition(f, cfg, b) {
            facts.assume(f, cond, taken);
        }
        removed.clear();
        for k in 0..f.blocks[b.index()].insts.len() {
            let inst = f.blocks[b.index()].insts[k];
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
                            facts
                                .values
                                .resize(f.values.len(), Range::new(0, u32::MAX as u64));
                            facts.values[lit.index()] = Range::exact(truth as u64);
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
            let Some(r) = facts.result(f, inst, ty) else {
                continue;
            };
            facts.values[out.index()] = r;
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
