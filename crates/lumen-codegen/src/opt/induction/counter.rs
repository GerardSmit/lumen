//! Recover an exact integer induction variable from a floating-point
//! recurrence. No reassociation or approximate floating-point math.
use super::{edge_arg, Cfg, Constants, Edges, Loop};
use crate::ir::*;
use crate::cfg::{rare_in_loop, slow_paths};
use crate::settle::way_past;
use crate::unroll::peel_one;
use crate::version::Fast;
use crate::opt::integers::{leaf, whole_const};
use crate::opt::{const_of, exact_i32_operand, remove_params, signed_float_condition, ExactI32};

fn literal(f: &Function, v: Value) -> Option<i32> {
    match exact_i32_operand(f, v)? {
        ExactI32::Imm(n) => Some(n),
        ExactI32::Value(_) => None,
    }
}

fn increment(f: &Function, iv: Value, next: Value) -> Option<(Inst, i32)> {
    let ValueDef::Result(i, 0) = f.values[next.index()].def else {
        return None;
    };
    let InstData::Binary { op, args: [a, b] } = *f.inst(i) else {
        return None;
    };
    let delta = match op {
        BinaryOp::Fadd if a == iv => literal(f, b)?,
        BinaryOp::Fadd if b == iv => literal(f, a)?,
        BinaryOp::Fsub if a == iv => literal(f, b)?.checked_neg()?,
        _ => return None,
    };
    (delta != 0).then_some((i, delta))
}

fn contains(cfg: &Cfg, lp: &Loop, block: Block) -> bool {
    lp.blocks
        .binary_search_by_key(&cfg.rpo_index[block.index()], |b| cfg.rpo_index[b.index()])
        .is_ok()
}

/// A comparison that every backedge must pass. If this trip starts
/// with an exact I32, even the last successful step must still fit.
/// The base case is the exact I32 on the unique outside edge.
fn guard(
    f: &Function,
    cfg: &Cfg,
    lp: &Loop,
    latch: Block,
    iv: Value,
    delta: i32,
) -> Option<(Inst, IntCC, ExactI32)> {
    for &b in &lp.blocks {
        let InstData::Brif { cond, then, else_, .. } = f.inst(f.terminator(b)?) else {
            continue;
        };
        let ValueDef::Result(test, 0) = f.values[f.resolve(*cond).index()].def else {
            continue;
        };
        let InstData::FloatCmp { cc, args: [a, c] } = *f.inst(test) else {
            continue;
        };
        let cc = signed_float_condition(cc);
        let (cc, other) = if a == iv {
            (cc, c)
        } else if c == iv {
            (cc.swap(), a)
        } else {
            continue;
        };
        let Some(bound) = exact_i32_operand(f, other) else {
            continue;
        };
        if !cfg.dominates(b, latch) {
            continue;
        }
        let continuing = match (
            contains(cfg, lp, then.block),
            contains(cfg, lp, else_.block),
        ) {
            (true, false) => cc,
            (false, true) => cc.inverse(),
            _ => continue,
        };
        // A runtime bound can vary between iterations. A strict comparison
        // and a unit stride are safe even at the extreme of its type.
        let worst = match bound {
            ExactI32::Imm(n) => n,
            ExactI32::Value(_) if delta > 0 => i32::MAX,
            ExactI32::Value(_) => i32::MIN,
        };
        let last = i64::from(worst) + i64::from(delta);
        let extreme = match continuing {
            IntCC::Slt if delta > 0 => last - 1,
            IntCC::Sle if delta > 0 => last,
            IntCC::Sgt if delta < 0 => last + 1,
            IntCC::Sge if delta < 0 => last,
            _ => continue,
        };
        if i32::try_from(extreme).is_ok() {
            return Some((test, cc, bound));
        }
    }
    None
}

/// A word reader can also be at the end of an exact sum or product.
fn reaches(f: &Function, v: Value, iv: Value, depth: u8) -> bool {
    let v = f.resolve(v);
    if v == iv { return true; }
    if depth == 0 { return false; }
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return false };
    match *f.inst(i) {
        InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul, args } => {
            args.into_iter().any(|a| reaches(f, a, iv, depth - 1))
        }
        _ => false,
    }
}

/// Use I32 loop control when the counter is needed as an integer, or
/// only for the bound and step. Widen it for any other readers.
/// The supplied CFG remains valid because the transformation changes
/// neither blocks nor edges.
pub fn narrow_float_counters(f: &mut Function, cfg: &Cfg) -> bool {
    if !f.layout.iter().skip(1).any(|b| {
        f.blocks[b.index()]
            .params
            .iter()
            .any(|&v| f.value_type(v) == Type::F64)
    }) {
        return false;
    }
    let mut constants = Constants::default();
    let mut changed = false;
    for lp in cfg.natural_loops() {
        let h = lp.header;
        let Some(edges) = Edges::new(f, cfg, h) else {
            continue;
        };
        let (enter, latch) = (edges.enter.0, edges.back.0);
        // Keep the search linear in the number of candidate parameters
        // plus at most a small number of scans of this loop.
        let mut budget = 4;
        for k in 0..f.blocks[h.index()].params.len() {
            let iv = f.blocks[h.index()].params[k];
            if f.value_type(iv) != Type::F64 {
                continue;
            }
            let initial = edge_arg(f, edges.enter, k);
            let Some(start) = exact_i32_operand(f, initial) else {
                continue;
            };
            // A zero-trip exit may expose the sign bit of the initial value.
            if const_of(f, initial) == Some((-0.0f64).to_bits()) {
                continue;
            }
            let next = edge_arg(f, edges.back, k);
            let Some((step, delta)) = increment(f, iv, next) else {
                continue;
            };
            if budget == 0 {
                break;
            }
            budget -= 1;
            let Some((test, cc, bound)) = guard(f, cfg, lp, latch, iv, delta) else {
                continue;
            };
            // An exit phi can carry the widened counter without a
            // conversion on the continuing path. The branch condition
            // itself is always I32.
            let used = lp.blocks.iter().any(|b| {
                f.blocks[b.index()].insts.iter().any(|&inst| {
                    if inst == test || inst == step {
                        return false;
                    }
                    let data = f.inst(inst);
                    if let InstData::Brif { then, else_, .. } = data {
                        return [then, else_]
                            .iter()
                            .any(|dest| dest.args.contains(&iv) && contains(cfg, lp, dest.block));
                    }
                    let mut uses = false;
                    data.for_each_arg(|arg| uses |= arg == iv);
                    uses
                })
            });
            if used && !lp.blocks.iter().any(|b| f.blocks[b.index()].insts.iter().any(|&i| {
                matches!(*f.inst(i), InstData::Convert { op: ConvOp::ToInt32Modulo | ConvOp::ToSintAny, arg, .. } if reaches(f, arg, iv, 3))
            })) {
                continue;
            }

            let [first, stride, limit] =
                [start, ExactI32::Imm(delta), bound].map(|operand| match operand {
                    ExactI32::Value(v) => v,
                    ExactI32::Imm(n) => constants.get(f, Type::I32, n as u64),
                });
            let counter = f.append_block_param(h, Type::I32);
            let update = f.make_inst(InstData::Binary {
                op: BinaryOp::Iadd,
                args: [counter, stride],
            });
            let body = &mut f.blocks[latch.index()].insts;
            body.insert(body.len() - 1, update);
            let end = f.results(update)[0];
            let incoming = [
                (f.terminator(enter).unwrap(), edges.enter.1 as u32),
                (f.terminator(latch).unwrap(), edges.back.1 as u32),
            ];
            for ((inst, slot), arg) in incoming.into_iter().zip([first, end]) {
                f.insts[inst.index()]
                    .successor_mut(slot as usize)
                    .args
                    .push(arg);
            }
            f.insts[test.index()] = InstData::IntCmp {
                cc,
                args: [counter, limit],
            };
            let widen = f.make_inst(InstData::Convert {
                op: ConvOp::FromSint,
                to: Type::F64,
                arg: counter,
            });
            f.blocks[h.index()].insts.insert(0, widen);
            f.replace_uses(iv, f.results(widen)[0]);
            let mut drop = vec![false; f.blocks[h.index()].params.len()];
            drop[k] = true;
            remove_params(f, h, &drop, &incoming);
            changed = true;
            break;
        }
    }
    constants.insert(f);
    if changed {
        f.resolve_aliases();
    }
    changed
}

/// Whether an iteration of `lp` that takes no slow way reads `v`, other than to pass it on over the edge
/// `back` and in what `except` tells.
fn read_often(f: &Function, cfg: &Cfg, lp: &Loop, slow: &[bool], v: Value, back: (Block, usize), except: impl Fn(Inst) -> bool) -> bool {
    lp.blocks.iter().filter(|b| !slow[b.index()]).any(|&b| {
        f.blocks[b.index()].insts.iter().any(|&i| {
            let data = f.inst(i);
            if data.is_terminator() {
                let mut read = false;
                if !matches!(data, InstData::Brif { .. } | InstData::Jump { .. }) {
                    data.for_each_arg(|a| read |= f.resolve(a) == v);
                } else {
                    read = data.successors().iter().enumerate().any(|(slot, c)| {
                        (b, slot) != back
                            && contains(cfg, lp, c.block)
                            && !slow[c.block.index()]
                            && c.args.iter().any(|&a| f.resolve(a) == v)
                    });
                }
                return read;
            }
            let mut read = false;
            data.for_each_arg(|a| read |= f.resolve(a) == v);
            read && !except(i)
        })
    })
}

/// Outside the fast copies: count in an I64 what no iteration goes on without finding to be an integer,
/// and a small one.
///
/// The F64 a loop starts with may be any. When it is no integer the first iteration is the last one, so
/// that the tests, which do not change then, are made before the loop; what else reads the counter there
/// gets the F64 itself.
pub(crate) fn follow_small_counters(f: &mut Function, cfg: &Cfg) -> bool {
    let mut constants = Constants::default();
    let mut changed = false;
    let slow = slow_paths(f, cfg);
    for lp in cfg.natural_loops() {
        let h = lp.header;
        let Some(edges) = Edges::new(f, cfg, h) else { continue };
        let (ph, latch) = (edges.enter.0, edges.back.0);
        let mut at = 0;
        while at < f.blocks[h.index()].params.len() {
            let k = at;
            at += 1;
            let iv = f.blocks[h.index()].params[k];
            if f.value_type(iv) != Type::F64 {
                continue;
            }
            let next = edge_arg(f, edges.back, k);
            let Some((step, delta)) = increment(f, iv, next) else { continue };
            let u = uses(f, cfg, lp, latch, iv, None);
            if !u.whole || !u.small || u.ints.is_empty() {
                continue;
            }
            let initial = edge_arg(f, edges.enter, k);
            let known = literal(f, initial).filter(|_| const_of(f, initial) != Some((-0.0f64).to_bits()));
            let bound = u.limit.filter(|_| !u.inclusive);
            let limit = bound.map(|l| l.1);
            let read = known.is_none()
                && (read_often(f, cfg, lp, &slow, iv, edges.back, |i| {
                    i == step || Some(i) == limit || matches!(f.inst(i), InstData::Convert { op: ConvOp::ToSintAny, .. }) || u.checks.iter().any(|c| c.0 == i)
                }) || read_often(f, cfg, lp, &slow, next, edges.back, |_| false));

            let mut before: Vec<Inst> = Vec::new();
            let mut make = |f: &mut Function, data: InstData| {
                let i = f.make_inst(data);
                before.push(i);
                f.results(i)[0]
            };
            let (start, whole) = match known {
                Some(n) => (constants.get(f, Type::I64, i64::from(n) as u64), None),
                None => {
                    let n = make(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: initial });
                    let back = make(f, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: n });
                    (n, Some(make(f, InstData::FloatCmp { cc: FloatCC::Eq, args: [back, initial] })))
                }
            };
            let below = bound.filter(|_| !read).map(|(limit, test)| {
                let mut end = small_end(f, &mut constants, limit, &mut make);
                if let Some(whole) = whole {
                    let first = make(f, InstData::FloatCmp { cc: FloatCC::Lt, args: [initial, limit] });
                    let [yes, no] = [i64::MAX, i64::MIN].map(|n| constants.get(f, Type::I64, n as u64));
                    let once = make(f, InstData::Select { cond: first, if_true: yes, if_false: no });
                    end = make(f, InstData::Select { cond: whole, if_true: end, if_false: once });
                }
                (test, end)
            });
            let body = &mut f.blocks[ph.index()].insts;
            let end = body.len() - 1;
            body.splice(end..end, before);

            let counter = f.append_block_param(h, Type::I64);
            let stride = constants.get(f, Type::I64, i64::from(delta) as u64);
            let update = f.make_inst(InstData::Binary { op: BinaryOp::Iadd, args: [counter, stride] });
            let body = &mut f.blocks[latch.index()].insts;
            body.insert(body.len() - 1, update);
            let next = f.results(update)[0];
            for ((from, slot), arg) in [(edges.enter, start), (edges.back, next)] {
                let t = f.terminator(from).expect("an edge comes from a branch");
                f.insts[t.index()].successor_mut(slot).args.push(arg);
            }
            for (i, holds) in u.checks {
                match whole {
                    None => f.insts[i.index()] = InstData::Iconst { ty: Type::I32, imm: i64::from(holds) },
                    Some(whole) => {
                        let zero = constants.get(f, Type::I32, 0);
                        let cc = if holds { IntCC::Ne } else { IntCC::Eq };
                        f.insts[i.index()] = InstData::IntCmp { cc, args: [whole, zero] };
                    }
                }
            }
            for v in u.ints {
                f.replace_uses(v, counter);
            }
            changed = true;
            if read {
                f.resolve_aliases();
                continue;
            }
            if let Some((test, end)) = below {
                f.insts[test.index()] = InstData::IntCmp { cc: IntCC::Slt, args: [counter, end] };
            }
            let mut made = vec![f.make_inst(InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: counter })];
            let mut number = f.results(made[0])[0];
            if whole.is_some() {
                let first = f.make_inst(InstData::IntCmp { cc: IntCC::Eq, args: [counter, start] });
                let pick = f.make_inst(InstData::Select { cond: f.results(first)[0], if_true: initial, if_false: number });
                made.extend([first, pick]);
                number = f.results(pick)[0];
            }
            f.blocks[h.index()].insts.splice(0..0, made);
            f.replace_uses(iv, number);
            f.resolve_aliases();
            let incoming: Vec<(Inst, u32)> = [edges.enter, edges.back]
                .iter()
                .map(|&(from, slot)| (f.terminator(from).expect("an edge comes from a branch"), slot as u32))
                .collect();
            let mut drop = vec![false; f.blocks[h.index()].params.len()];
            drop[k] = true;
            remove_params(f, h, &drop, &incoming);
            at = k;
        }
    }
    constants.insert(f);
    changed
}

/// The I64 that just the integers below the F64 `limit` are below, with what `make` adds. No integer but
/// those that a loop starts with is far from zero.
fn small_end(f: &mut Function, constants: &mut Constants, limit: Value, make: &mut impl FnMut(&mut Function, InstData) -> Value) -> Value {
    if let Some(ExactI32::Imm(_) | ExactI32::Value(_)) = exact_i32_operand(f, limit) {
        return whole_end(f, constants, limit, false, make);
    }
    const TOP: f64 = 9223372036854775808.0;
    let (top, bottom) = (constants.get(f, Type::F64, TOP.to_bits()), constants.get(f, Type::F64, (-TOP).to_bits()));
    let up = make(f, InstData::Unary { op: UnaryOp::Ceil, arg: limit });
    let end = make(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: up });
    let [most, least] = [i64::MAX, i64::MIN].map(|n| constants.get(f, Type::I64, n as u64));
    let under = make(f, InstData::FloatCmp { cc: FloatCC::Lt, args: [limit, top] });
    let end = make(f, InstData::Select { cond: under, if_true: end, if_false: most });
    // Not of what is no number either.
    let over = make(f, InstData::FloatCmp { cc: FloatCC::Gt, args: [limit, bottom] });
    make(f, InstData::Select { cond: over, if_true: end, if_false: least })
}

/// The F64 that `v` is the conversion to I64 of.
fn converted(f: &Function, v: Value) -> Option<Value> {
    match f.values[f.resolve(v).index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg } => Some(f.resolve(arg)),
            _ => None,
        },
        _ => None,
    }
}

/// Of a comparison that tells whether an F64 is an integer: the F64, and whether the comparison
/// holds when it is one.
fn whole_test(f: &Function, i: Inst) -> Option<(Value, bool)> {
    let InstData::FloatCmp { cc, args } = *f.inst(i) else { return None };
    let holds = match cc {
        FloatCC::Eq => true,
        FloatCC::Ne => false,
        _ => return None,
    };
    let [a, b] = args.map(|v| f.resolve(v));
    [(a, b), (b, a)].into_iter().find_map(|(back, x)| {
        let ValueDef::Result(c, 0) = f.values[back.index()].def else { return None };
        let InstData::Convert { op: ConvOp::FromSint, arg, .. } = *f.inst(c) else { return None };
        (converted(f, arg)? == x).then_some((x, holds))
    })
}

/// Whether `v`, an I64, is always from 0 up to a number that leaves room for a step below the
/// integers an F64 cannot hold, looking through `depth` places where ways meet.
fn small(f: &Function, cfg: &Cfg, v: Value, depth: u32) -> bool {
    if let Some(n) = const_of(f, v) {
        return n < 1 << 52;
    }
    match f.values[f.resolve(v).index()].def {
        ValueDef::Param(b, k) if depth > 0 && b != f.entry() => cfg.preds[b.index()].iter().all(|&p| {
            f.terminator(p).is_some_and(|t| {
                f.inst(t).successors().iter().all(|c| c.block != b || small(f, cfg, c.args[k as usize], depth - 1))
            })
        }),
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Load { kind, .. } => {
                matches!(kind, MemKind::I64U8 | MemKind::I64U16 | MemKind::I64U32)
                    || f.mem_flags(i).length_max(kind).is_some()
            }
            InstData::Convert { op: ConvOp::Uext, arg, .. } => f.value_type(arg) == Type::I32,
            _ => false,
        },
        _ => false,
    }
}

/// The step of a counter without a known end, at most.
const MOST_ENDLESS: u32 = 1024;

/// Integers up to this one are exact in an F64, and so is the next.
const EXACT: f64 = 9007199254740992.0;

/// Whether every back edge of the loop comes from where `b` branches to when its condition holds,
/// or does not, as `holds` says.
fn passes(f: &Function, cfg: &Cfg, b: Block, latch: Block, holds: bool) -> bool {
    let Some(InstData::Brif { then, else_, .. }) = f.terminator(b).map(|t| f.inst(t)) else { return false };
    let to = if holds { then.block } else { else_.block };
    then.block != else_.block && cfg.preds[to.index()] == [b] && cfg.dominates(to, latch)
}

/// What an F64 counter of a loop is compared and converted with.
struct Uses {
    /// Its conversions to I64.
    ints: Vec<Value>,
    /// Those of what it is in the next iteration.
    next_ints: Vec<Inst>,
    /// The tests that it is an integer, now or in the next iteration, and whether they hold when it is.
    checks: Vec<(Inst, bool)>,
    /// No iteration goes on without passing one of them.
    whole: bool,
    /// The number every iteration that goes on finds it below, which the loop does not change, and
    /// the comparison.
    limit: Option<(Value, Inst)>,
    /// That may be the number itself.
    inclusive: bool,
    /// Every iteration that goes on finds it from 0 up to a small number.
    small: bool,
}

impl Uses {
    /// Whether steps of `delta` stop before it gets too big.
    fn ends(&self, delta: i32) -> bool {
        self.small || self.limit.is_some() && delta > 0
    }

    /// Without an end it can start where it takes hours to get past the integers that are exact.
    fn can_follow(&self, delta: i32) -> bool {
        self.ends(delta) || delta.unsigned_abs() <= MOST_ENDLESS
    }
}

/// `next` is what `iv` is in the next iteration, where tests of that count too.
fn uses(f: &Function, cfg: &Cfg, lp: &Loop, latch: Block, iv: Value, next: Option<Value>) -> Uses {
    let mut u = Uses { ints: Vec::new(), next_ints: Vec::new(), checks: Vec::new(), whole: false, limit: None, inclusive: false, small: false };
    let mut inside = vec![false; f.values.len()];
    for &b in &lp.blocks {
        f.blocks[b.index()].params.iter().for_each(|p| inside[p.index()] = true);
        for &i in &f.blocks[b.index()].insts {
            f.results(i).iter().for_each(|r| inside[r.index()] = true);
            match *f.inst(i) {
                InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg } if f.resolve(arg) == iv => u.ints.push(f.results(i)[0]),
                InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg } if Some(f.resolve(arg)) == next => u.next_ints.push(i),
                InstData::FloatCmp { .. } => u.checks.extend(whole_test(f, i).filter(|t| t.0 == iv || Some(t.0) == next).map(|t| (i, t.1))),
                _ => {}
            }
        }
    }
    for &b in &lp.blocks {
        let Some(&InstData::Brif { cond, .. }) = f.terminator(b).map(|t| f.inst(t)) else { continue };
        let ValueDef::Result(test, 0) = f.values[f.resolve(cond).index()].def else { continue };
        if let Some(&(_, holds)) = u.checks.iter().find(|c| c.0 == test) {
            u.whole |= passes(f, cfg, b, latch, holds);
            continue;
        }
        match *f.inst(test) {
            InstData::FloatCmp { cc, args } => {
                let [x, y] = args.map(|v| f.resolve(v));
                let bound = match cc {
                    FloatCC::Lt | FloatCC::Le if x == iv => y,
                    FloatCC::Gt | FloatCC::Ge if y == iv => x,
                    _ => continue,
                };
                if !inside[bound.index()] && passes(f, cfg, b, latch, true) {
                    u.limit = Some((bound, test));
                    u.inclusive = matches!(cc, FloatCC::Le | FloatCC::Ge);
                }
            }
            InstData::IntCmp { cc, args } => {
                let [x, y] = args.map(|v| f.resolve(v));
                let (cc, bound) = if u.ints.contains(&x) {
                    (cc, y)
                } else if u.ints.contains(&y) {
                    (cc.swap(), x)
                } else {
                    continue;
                };
                u.small |= [(true, cc), (false, cc.inverse())]
                    .into_iter()
                    .any(|(side, cc)| matches!(cc, IntCC::Ult | IntCC::Ule) && passes(f, cfg, b, latch, side))
                    && small(f, cfg, bound, 3);
            }
            _ => {}
        }
    }
    u
}

/// In the fast copies of loops, count in an I64 instead of an F64 that no iteration goes on
/// without finding to be an integer.
///
/// The two are equal in every iteration when they are in the first and no number they reach is
/// too big for an F64 to hold exactly: that is checked on the way in, once.
pub(crate) fn follow_whole_counters(f: &mut Function, cfg_slot: &mut Option<Cfg>, copies: &[Fast]) -> bool {
    let mut constants = Constants::default();
    let mut changed = false;
    for copy in copies {
        let mut peeled = false;
        loop {
            let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(f));
            let Some(lp) = cfg.natural_loops().iter().find(|lp| lp.header == copy.header) else {
                *cfg_slot = Some(cfg);
                break;
            };
            let mut first = false;
            if follow(f, &cfg, lp, copy, &mut constants, &mut first) {
                f.resolve_aliases();
                changed = true;
                if !first {
                    break;
                }
                continue;
            }
            let hot = if first && !peeled { one_iteration(f, &cfg, lp) } else { None };
            let blocks = lp.blocks.clone();
            *cfg_slot = Some(cfg);
            let Some(hot) = hot else { break };
            peel_one(f, cfg_slot, copy.header, &blocks, &hot, &[]);
            f.resolve_aliases();
            peeled = true;
            changed = true;
        }
    }
    constants.insert(f);
    changed
}

/// Instructions of an iteration that is put before its loop, at most.
const MAX_FIRST: usize = 160;

/// The blocks to put before the loop `lp` for one iteration of it, where that is little.
fn one_iteration(f: &Function, cfg: &Cfg, lp: &Loop) -> Option<Vec<Block>> {
    let latch = Edges::new(f, cfg, lp.header)?.back.0;
    if !matches!(f.terminator(latch).map(|t| f.inst(t)), Some(InstData::Jump { .. })) {
        return None;
    }
    if cfg.natural_loops().iter().any(|l| l.header != lp.header && lp.blocks.contains(&l.header)) {
        return None;
    }
    let rare = rare_in_loop(f, cfg, lp);
    let hot: Vec<Block> = lp.blocks.iter().copied().filter(|b| !rare[b.index()]).collect();
    let size: usize = hot.iter().map(|b| f.blocks[b.index()].insts.len()).sum();
    (size <= MAX_FIRST && hot.contains(&lp.header) && hot.contains(&latch)).then_some(hot)
}

/// The I64 that the F64 `v` was found to be, and to be small, on every way to `at`.
fn found_whole(f: &Function, cfg: &Cfg, v: Value, at: Block) -> Option<Value> {
    let v = f.resolve(v);
    let (mut int, mut below) = (None, Vec::new());
    let mut to = at;
    for _ in 0..64 {
        let Some(b) = cfg.idom.get(to.index()).copied().flatten().filter(|&b| b != to) else { break };
        if let Some(&InstData::Brif { cond, ref then, ref else_, .. }) = f.terminator(b).map(|t| f.inst(t)) {
            let on = |side: Block| then.block != else_.block && cfg.preds[side.index()] == [b] && cfg.dominates(side, at);
            let side = if on(then.block) { Some(true) } else { on(else_.block).then_some(false) };
            if let (Some(side), ValueDef::Result(test, 0)) = (side, f.values[f.resolve(cond).index()].def) {
                match *f.inst(test) {
                    InstData::FloatCmp { args, .. } if whole_test(f, test) == Some((v, side)) => {
                        int = args.iter().find_map(|&a| match f.values[f.resolve(a).index()].def {
                            ValueDef::Result(c, 0) => match *f.inst(c) {
                                InstData::Convert { op: ConvOp::FromSint, arg, .. } if converted(f, arg) == Some(v) => Some(f.resolve(arg)),
                                _ => None,
                            },
                            _ => None,
                        });
                    }
                    InstData::IntCmp { cc, args: [x, y] } => {
                        for (x, y, cc) in [(x, y, cc), (y, x, cc.swap())] {
                            let cc = if side { cc } else { cc.inverse() };
                            if matches!(cc, IntCC::Ult | IntCC::Ule) && small(f, cfg, y, 3) {
                                below.push(f.resolve(x));
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(int) = int.filter(|x| below.contains(x)) {
                    return Some(int);
                }
            }
        }
        to = b;
    }
    None
}

/// The I64 that the integers of an F64 are below when they are below the F64 `limit`, or at most when they
/// are at most that if it is `inclusive`, with what `make` adds.
fn whole_end(f: &mut Function, constants: &mut Constants, limit: Value, inclusive: bool, make: &mut impl FnMut(&mut Function, InstData) -> Value) -> Value {
    match exact_i32_operand(f, limit) {
        Some(ExactI32::Imm(n)) => constants.get(f, Type::I64, i64::from(n) as u64),
        Some(ExactI32::Value(n)) => make(f, InstData::Convert { op: ConvOp::Sext, to: Type::I64, arg: n }),
        None => {
            // No counter gets past the bounds, nor to anything from what is not a number.
            let most = constants.get(f, Type::F64, EXACT.to_bits());
            let least = constants.get(f, Type::F64, (-EXACT).to_bits());
            let over = make(f, InstData::FloatCmp { cc: FloatCC::Gt, args: [limit, least] });
            let limit = make(f, InstData::Select { cond: over, if_true: limit, if_false: least });
            let under = make(f, InstData::FloatCmp { cc: FloatCC::Lt, args: [limit, most] });
            let limit = make(f, InstData::Select { cond: under, if_true: limit, if_false: most });
            let op = if inclusive { UnaryOp::Floor } else { UnaryOp::Ceil };
            let end = make(f, InstData::Unary { op, arg: limit });
            make(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: end })
        }
    }
}

/// `v + n` that the I64 `v` is, or itself.
fn offset(f: &Function, v: Value) -> (Value, i64) {
    let v = f.resolve(v);
    if let ValueDef::Result(i, 0) = f.values[v.index()].def {
        if let InstData::Binary { op, args: [x, n] } = *f.inst(i) {
            match (op, const_of(f, n)) {
                (BinaryOp::Iadd, Some(n)) => return (f.resolve(x), n as i64),
                (BinaryOp::Isub, Some(n)) => return (f.resolve(x), (n as i64).wrapping_neg()),
                _ => {}
            }
        }
    }
    (v, 0)
}

/// What the I64s a loop may count from are within: it does not get from there to [`EXACT`].
const NEAR: i64 = 1 << 52;

/// Whether the I64 `v` is within [`NEAR`] of zero on every way to the end of `at`, looking through `depth`
/// places where ways meet.
fn near(f: &Function, cfg: &Cfg, v: Value, at: Block, depth: u32) -> bool {
    let v = f.resolve(v);
    if let Some(n) = const_of(f, v) {
        return (n as i64).unsigned_abs() <= NEAR as u64;
    }
    if small(f, cfg, v, 0) {
        return true;
    }
    if let ValueDef::Param(b, k) = f.values[v.index()].def {
        let met = depth > 0
            && b != f.entry()
            && cfg.preds[b.index()].iter().all(|&p| {
                f.terminator(p).is_some_and(|t| f.inst(t).successors().iter().all(|c| c.block != b || near(f, cfg, c.args[k as usize], p, depth - 1)))
            });
        if met {
            return true;
        }
    }
    tested_within(f, cfg, v, at).is_some_and(|most| most <= NEAR as u64)
}

/// How far from zero the I64 `v` is at most where `at` ends, by a test that every way there passed.
pub(crate) fn tested_within(f: &Function, cfg: &Cfg, v: Value, at: Block) -> Option<u64> {
    let v = f.resolve(v);
    let mut to = at;
    for _ in 0..64 {
        let b = cfg.idom.get(to.index()).copied().flatten().filter(|&b| b != to)?;
        if let Some(&InstData::Brif { cond, ref then, ref else_, .. }) = f.terminator(b).map(|t| f.inst(t)) {
            if then.block != else_.block && cfg.preds[then.block.index()] == [b] && cfg.dominates(then.block, at) {
                if let Some(most) = says_within(f, cond, v, 6) {
                    return Some(most);
                }
            }
        }
        to = b;
    }
    None
}

/// How far from zero the I64 `v` is at most when `cond` holds, which may be made of tests that all do.
fn says_within(f: &Function, cond: Value, v: Value, depth: u32) -> Option<u64> {
    let ValueDef::Result(test, 0) = f.values[f.resolve(cond).index()].def else { return None };
    match *f.inst(test) {
        InstData::Binary { op: BinaryOp::Band, args: [a, b] } if depth > 0 => {
            says_within(f, a, v, depth - 1).or_else(|| says_within(f, b, v, depth - 1))
        }
        InstData::IntCmp { cc: IntCC::Ule, args: [x, span] } => {
            let (of, n) = offset(f, x);
            if of != v {
                return None;
            }
            let span = i64::try_from(const_of(f, span)?).ok()?;
            let least = n.checked_neg()?;
            Some(least.unsigned_abs().max(least.checked_add(span)?.unsigned_abs()))
        }
        _ => None,
    }
}

/// Of a loop that goes on while the I64 `iv` is below an F64 it does not change, or is at most that: the
/// comparison, that number, whether it is included and the block behind it.
fn float_limit(f: &Function, cfg: &Cfg, lp: &Loop, latch: Block, iv: Value) -> Option<(Inst, Value, bool, Block)> {
    let outside = |v: Value| match f.values[v.index()].def {
        ValueDef::Param(b, _) => !contains(cfg, lp, b),
        ValueDef::Result(i, _) => !lp.blocks.iter().any(|b| f.blocks[b.index()].insts.contains(&i)),
        ValueDef::Alias(_) => false,
    };
    lp.blocks.iter().find_map(|&b| {
        let InstData::Brif { cond, then, .. } = f.inst(f.terminator(b)?) else { return None };
        let ValueDef::Result(test, 0) = f.values[f.resolve(*cond).index()].def else { return None };
        let InstData::FloatCmp { cc, args } = *f.inst(test) else { return None };
        let [x, y] = args.map(|v| f.resolve(v));
        let (count, limit) = match cc {
            FloatCC::Lt | FloatCC::Le => (x, y),
            FloatCC::Gt | FloatCC::Ge => (y, x),
            _ => return None,
        };
        let inclusive = matches!(cc, FloatCC::Le | FloatCC::Ge);
        let ValueDef::Result(c, 0) = f.values[count.index()].def else { return None };
        let InstData::Convert { op: ConvOp::FromSint, arg, .. } = *f.inst(c) else { return None };
        (f.resolve(arg) == iv && contains(cfg, lp, then.block) && passes(f, cfg, b, latch, true) && outside(limit)).then_some((test, limit, inclusive, then.block))
    })
}

/// In loops that count in an I64 by little steps up to an F64: compare integers, and leave out the tests
/// that every number below the limit passes.
pub(crate) fn whole_limits(f: &mut Function, cfg: &Cfg) -> bool {
    /// The most a loop counts by: it would take years to count past what an F64 has.
    const STEP: i64 = 4;
    let mut constants = Constants::default();
    let mut changed = false;
    for lp in cfg.natural_loops() {
        let h = lp.header;
        let Some(edges) = Edges::new(f, cfg, h) else { continue };
        let (from, latch) = (edges.enter.0, edges.back.0);
        for k in 0..f.blocks[h.index()].params.len() {
            let iv = f.blocks[h.index()].params[k];
            if f.value_type(iv) != Type::I64 {
                continue;
            }
            let next = edge_arg(f, edges.back, k);
            let (of, by) = offset(f, next);
            if of != iv || !(1..=STEP).contains(&by) || !near(f, cfg, edge_arg(f, edges.enter, k), from, 3) {
                continue;
            }
            let Some((test, limit, inclusive, body)) = float_limit(f, cfg, lp, latch, iv) else { continue };
            let mut before: Vec<Inst> = Vec::new();
            let end = whole_end(f, &mut constants, limit, inclusive, &mut |f, data| {
                let i = f.make_inst(data);
                before.push(i);
                f.results(i)[0]
            });
            let insts = &mut f.blocks[from.index()].insts;
            let at = insts.len() - 1;
            insts.splice(at..at, before);
            f.insts[test.index()] = InstData::IntCmp { cc: if inclusive { IntCC::Sle } else { IntCC::Slt }, args: [iv, end] };
            let (least, most) = (-NEAR, EXACT as i64 - 1);
            let mut sure: Vec<Inst> = Vec::new();
            for &b in lp.blocks.iter().filter(|&&b| cfg.dominates(body, b)) {
                for &i in &f.blocks[b.index()].insts {
                    let InstData::IntCmp { cc: IntCC::Ule, args: [x, span] } = *f.inst(i) else { continue };
                    let Some(span) = const_of(f, span) else { continue };
                    let (mut of, mut n) = offset(f, x);
                    if of == f.resolve(next) {
                        (of, n) = (iv, n.wrapping_add(by));
                    } else if of != iv {
                        let (under, more) = offset(f, of);
                        (of, n) = (under, n.wrapping_add(more));
                    }
                    let (low, high) = (least.checked_add(n), most.checked_add(n));
                    if of == iv && low.is_some_and(|low| low >= 0) && high.is_some_and(|high| high as u64 <= span) {
                        sure.push(i);
                    }
                }
            }
            for i in sure {
                f.insts[i.index()] = InstData::Iconst { ty: Type::I32, imm: 1 };
            }
            changed = true;
        }
    }
    constants.insert(f);
    if changed {
        f.resolve_aliases();
    }
    changed
}

/// Whether the F64 `v` is `iv` or an integer whatever that is, looking through `depth` places where ways meet.
fn whole_or(f: &Function, cfg: &Cfg, v: Value, iv: Value, depth: u32) -> bool {
    let v = f.resolve(v);
    if v == iv || whole_const(f, v).is_some() {
        return true;
    }
    match f.values[v.index()].def {
        ValueDef::Param(b, k) if depth > 0 && b != f.entry() => cfg.preds[b.index()].iter().all(|&p| {
            f.terminator(p).is_some_and(|t| f.inst(t).successors().iter().all(|c| c.block != b || whole_or(f, cfg, c.args[k as usize], iv, depth - 1)))
        }),
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Select { if_true, if_false, .. } if depth > 0 => [if_true, if_false].iter().all(|&v| whole_or(f, cfg, v, iv, depth - 1)),
            _ => leaf(f, cfg, i).is_some(),
        },
        _ => false,
    }
}

/// Whether the usual blocks of `lp` mostly take the F64 `iv` as an integer.
fn read_whole(f: &Function, cfg: &Cfg, lp: &Loop, iv: Value) -> bool {
    let rare = rare_in_loop(f, cfg, lp);
    let (mut ints, mut others) = (0, 0);
    for &i in lp.blocks.iter().filter(|b| !rare[b.index()]).flat_map(|b| &f.blocks[b.index()].insts) {
        let data = f.inst(i);
        match data {
            InstData::Convert { op: ConvOp::ToInt32Modulo | ConvOp::ToSint | ConvOp::ToSintAny | ConvOp::ToSintSat | ConvOp::ToSintWhole, arg, .. } => {
                ints += u32::from(f.resolve(*arg) == iv);
            }
            InstData::FloatCmp { .. } => {}
            _ if data.is_terminator() => {}
            _ => data.for_each_arg(|a| others += u32::from(f.resolve(a) == iv)),
        }
    }
    ints > others
}

/// Whether the loop `lp` has a number that is an integer in every iteration when it is in the first, and
/// that does start at one if there is a way past the loop for others: a counter that
/// [`follow_whole_counters`] would follow, or what [`crate::opt::integers::keep_integers`] would keep.
pub(crate) fn lacks_door(f: &Function, cfg: &Cfg, lp: &Loop) -> bool {
    let Some(edges) = Edges::new(f, cfg, lp.header) else { return false };
    let latch = edges.back.0;
    f.blocks[lp.header.index()].params.iter().enumerate().any(|(k, &iv)| {
        if f.value_type(iv) != Type::F64 || const_of(f, edge_arg(f, edges.enter, k)).is_some() {
            return false;
        }
        let next = f.resolve(edge_arg(f, edges.back, k));
        let Some((_, delta)) = increment(f, iv, next) else {
            return next != iv && !whole_or(f, cfg, edge_arg(f, edges.enter, k), iv, 3) && whole_or(f, cfg, next, iv, 3) && read_whole(f, cfg, lp, iv);
        };
        let u = uses(f, cfg, lp, latch, iv, Some(next));
        u.whole && u.can_follow(delta)
    })
}

/// `first` is set when a counter could be followed if it were known what it is after an iteration.
fn follow(f: &mut Function, cfg: &Cfg, lp: &Loop, copy: &Fast, constants: &mut Constants, first: &mut bool) -> bool {
    let h = lp.header;
    let Some(edges) = Edges::new(f, cfg, h) else { return false };
    let (ph, latch) = (edges.enter.0, edges.back.0);
    if !matches!(f.terminator(ph).map(|t| f.inst(t)), Some(InstData::Jump { .. })) {
        return false;
    }
    // Where the loop is left to when its counter does not start at an integer.
    let past = Some(copy.fail).filter(|&b| cfg.is_reachable(b)).and_then(|b| way_past(f, cfg, ph, b));
    let mut need: Vec<Inst> = Vec::new();
    let mut changed = false;
    let mut at = 0;
    while at < f.blocks[h.index()].params.len() {
        let k = at;
        at += 1;
        let iv = f.blocks[h.index()].params[k];
        if f.value_type(iv) != Type::F64 {
            continue;
        }
        let next = f.resolve(edge_arg(f, edges.back, k));
        let Some((_, delta)) = increment(f, iv, next) else { continue };
        let u = uses(f, cfg, lp, latch, iv, Some(next));
        if !u.whole || !u.can_follow(delta) {
            continue;
        }
        let ends = u.ends(delta);
        let open = u.limit.filter(|&(limit, _)| u.inclusive && exact_i32_operand(f, limit).is_none()).map(|l| l.0);
        if open.is_some() && past.is_none() {
            continue;
        }
        let initial = edge_arg(f, edges.enter, k);
        if const_of(f, initial) == Some((-0.0f64).to_bits()) {
            continue;
        }
        let known = literal(f, initial);
        // One step from a number that was found to be an integer, a small one.
        let stepped = match f.values[f.resolve(initial).index()].def {
            ValueDef::Result(i, 0) if known.is_none() && u.small => match *f.inst(i) {
                InstData::Binary { op: BinaryOp::Fadd, args: [a, b] } => {
                    [(a, b), (b, a)].into_iter().find_map(|(x, n)| Some((literal(f, n).filter(|&n| n != 0)?, found_whole(f, cfg, x, ph)?)))
                }
                _ => None,
            },
            _ => None,
        };
        if known.is_none() && stepped.is_none() && past.is_none() {
            *first |= u.small;
            continue;
        }
        let mut before: Vec<Inst> = Vec::new();
        let mut make = |f: &mut Function, data: InstData| {
            let i = f.make_inst(data);
            before.push(i);
            f.results(i)[0]
        };
        let mut tests: Vec<Value> = Vec::new();
        let start = match (known, stepped) {
            (Some(n), _) => constants.get(f, Type::I64, i64::from(n) as u64),
            (None, Some((n, x))) => {
                let n = constants.get(f, Type::I64, i64::from(n) as u64);
                make(f, InstData::Binary { op: BinaryOp::Iadd, args: [x, n] })
            }
            (None, None) => {
                let n = make(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: initial });
                let back = make(f, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: n });
                // Its bits, so that minus zero is none.
                let [back, bits] = [back, initial].map(|arg| make(f, InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg }));
                tests.push(make(f, InstData::IntCmp { cc: IntCC::Eq, args: [back, bits] }));
                n
            }
        };
        let mut below = None;
        if let Some((limit, test)) = u.limit {
            below = Some((test, whole_end(f, constants, limit, u.inclusive, &mut make)));
        }
        if let Some(limit) = open {
            let most = constants.get(f, Type::F64, EXACT.to_bits());
            tests.push(make(f, InstData::FloatCmp { cc: FloatCC::Lt, args: [limit, most] }));
        }
        if !u.small {
            if known.is_none() {
                let reach = if ends { EXACT } else { EXACT / 2.0 };
                let least = constants.get(f, Type::F64, (-reach).to_bits());
                tests.push(make(f, InstData::FloatCmp { cc: FloatCC::Ge, args: [initial, least] }));
                if !ends {
                    let most = constants.get(f, Type::F64, reach.to_bits());
                    tests.push(make(f, InstData::FloatCmp { cc: FloatCC::Le, args: [initial, most] }));
                }
            }
        }
        let body = &mut f.blocks[ph.index()].insts;
        let end = body.len() - 1;
        body.splice(end..end, before);
        need.extend(tests.iter().map(|&t| match f.values[t.index()].def {
            ValueDef::Result(i, _) => i,
            _ => unreachable!("a comparison just made"),
        }));

        let counter = f.append_block_param(h, Type::I64);
        let stride = constants.get(f, Type::I64, i64::from(delta) as u64);
        let update = f.make_inst(InstData::Binary { op: BinaryOp::Iadd, args: [counter, stride] });
        let body = &mut f.blocks[latch.index()].insts;
        body.insert(body.len() - 1, update);
        let next = f.results(update)[0];
        for ((from, slot), arg) in [(edges.enter, start), (edges.back, next)] {
            let t = f.terminator(from).expect("an edge comes from a branch");
            f.insts[t.index()].successor_mut(slot).args.push(arg);
        }
        for (i, holds) in u.checks {
            f.insts[i.index()] = InstData::Iconst { ty: Type::I32, imm: i64::from(holds) };
        }
        for v in u.ints {
            f.replace_uses(v, counter);
        }
        for i in u.next_ints {
            f.insts[i.index()] = InstData::Binary { op: BinaryOp::Iadd, args: [counter, stride] };
        }
        if let Some((test, end)) = below {
            f.insts[test.index()] = InstData::IntCmp { cc: if u.inclusive { IntCC::Sle } else { IntCC::Slt }, args: [counter, end] };
        }
        // What still needs the F64 makes it: most often only the ways out.
        let number = f.make_inst(InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: counter });
        f.blocks[h.index()].insts.insert(0, number);
        f.replace_uses(iv, f.results(number)[0]);
        f.resolve_aliases();
        let incoming: Vec<(Inst, u32)> = [edges.enter, edges.back]
            .iter()
            .map(|&(from, slot)| (f.terminator(from).expect("an edge comes from a branch"), slot as u32))
            .collect();
        let mut drop = vec![false; f.blocks[h.index()].params.len()];
        drop[k] = true;
        remove_params(f, h, &drop, &incoming);
        at = k;
        changed = true;
    }
    if !need.is_empty() {
        let enter = f.blocks[ph.index()].insts.pop().expect("a preheader ends in a jump");
        let mut all: Option<Value> = None;
        for i in need {
            let ok = f.results(i)[0];
            all = Some(match all {
                None => ok,
                Some(a) => {
                    let and = f.make_inst(InstData::Binary { op: BinaryOp::Band, args: [a, ok] });
                    f.blocks[ph.index()].insts.push(and);
                    f.results(and)[0]
                }
            });
        }
        let next = f.create_block();
        let br = f.make_inst(InstData::Brif {
            cond: all.expect("there is a test"),
            then: BlockCall { block: next, args: ValueList::new() },
            else_: BlockCall { block: copy.fail, args: past.expect("only a counter with a way past it needs a test").into() },
            odds: Odds::default(),
        });
        f.blocks[ph.index()].insts.push(br);
        f.blocks[next.index()].insts.push(enter);
        let at = f.layout.iter().position(|&b| b == ph).map_or(f.layout.len(), |k| k + 1);
        f.layout.insert(at, next);
    }
    changed
}
