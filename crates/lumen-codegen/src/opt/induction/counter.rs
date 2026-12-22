//! Recover an exact integer induction variable from a floating-point
//! recurrence. No reassociation or approximate floating-point math.
use super::{edge_arg, Cfg, Constants, Edges, Loop};
use crate::ir::*;
use crate::settle::way_past;
use crate::version::Fast;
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
        let InstData::Brif { cond, then, else_ } = f.inst(f.terminator(b)?) else {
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

/// Use I32 loop control if the only repeated floating-point uses are
/// the bound and step. Convert back for exits, including early exits.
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
            if used {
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
            InstData::Load { kind, .. } => matches!(kind, MemKind::I64U8 | MemKind::I64U16 | MemKind::I64U32),
            InstData::Convert { op: ConvOp::Uext, arg, .. } => f.value_type(arg) == Type::I32,
            _ => false,
        },
        _ => false,
    }
}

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
    /// The tests that it is an integer, and whether they hold when it is.
    checks: Vec<(Inst, bool)>,
    /// No iteration goes on without passing one of them.
    whole: bool,
    /// The number every iteration that goes on finds it below, which the loop does not change, and
    /// the comparison.
    limit: Option<(Value, Inst)>,
    /// Every iteration that goes on finds it from 0 up to a small number.
    small: bool,
}

fn uses(f: &Function, cfg: &Cfg, lp: &Loop, latch: Block, iv: Value) -> Uses {
    let mut u = Uses { ints: Vec::new(), checks: Vec::new(), whole: false, limit: None, small: false };
    let mut inside = vec![false; f.values.len()];
    for &b in &lp.blocks {
        f.blocks[b.index()].params.iter().for_each(|p| inside[p.index()] = true);
        for &i in &f.blocks[b.index()].insts {
            f.results(i).iter().for_each(|r| inside[r.index()] = true);
            match *f.inst(i) {
                InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg } if f.resolve(arg) == iv => u.ints.push(f.results(i)[0]),
                InstData::FloatCmp { .. } => u.checks.extend(whole_test(f, i).filter(|t| t.0 == iv).map(|t| (i, t.1))),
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
                    FloatCC::Lt if x == iv => y,
                    FloatCC::Gt if y == iv => x,
                    _ => continue,
                };
                if !inside[bound.index()] && passes(f, cfg, b, latch, true) {
                    u.limit = Some((bound, test));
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
        let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(f));
        let done = cfg
            .natural_loops()
            .iter()
            .find(|lp| lp.header == copy.header)
            .is_some_and(|lp| follow(f, &cfg, lp, copy, &mut constants));
        if done {
            f.resolve_aliases();
            changed = true;
        } else {
            *cfg_slot = Some(cfg);
        }
    }
    constants.insert(f);
    changed
}

fn follow(f: &mut Function, cfg: &Cfg, lp: &Loop, copy: &Fast, constants: &mut Constants) -> bool {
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
        let Some((_, delta)) = increment(f, iv, edge_arg(f, edges.back, k)) else { continue };
        let u = uses(f, cfg, lp, latch, iv);
        if !u.whole || !u.small && (u.limit.is_none() || delta < 0) {
            continue;
        }
        let initial = edge_arg(f, edges.enter, k);
        if const_of(f, initial) == Some((-0.0f64).to_bits()) {
            continue;
        }
        let known = literal(f, initial);
        if known.is_none() && past.is_none() {
            continue;
        }
        let mut before: Vec<Inst> = Vec::new();
        let mut make = |f: &mut Function, data: InstData| {
            let i = f.make_inst(data);
            before.push(i);
            f.results(i)[0]
        };
        let mut tests: Vec<Value> = Vec::new();
        let start = match known {
            Some(n) => constants.get(f, Type::I64, i64::from(n) as u64),
            None => {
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
            let end = match exact_i32_operand(f, limit) {
                Some(ExactI32::Imm(n)) => Some(constants.get(f, Type::I64, i64::from(n) as u64)),
                Some(ExactI32::Value(n)) => Some(make(f, InstData::Convert { op: ConvOp::Sext, to: Type::I64, arg: n })),
                None if u.small => None,
                None => {
                    // No counter gets past the bounds, nor to anything from what is not a number.
                    let most = constants.get(f, Type::F64, EXACT.to_bits());
                    let least = constants.get(f, Type::F64, (-EXACT).to_bits());
                    let over = make(f, InstData::FloatCmp { cc: FloatCC::Gt, args: [limit, least] });
                    let limit = make(f, InstData::Select { cond: over, if_true: limit, if_false: least });
                    let under = make(f, InstData::FloatCmp { cc: FloatCC::Lt, args: [limit, most] });
                    let limit = make(f, InstData::Select { cond: under, if_true: limit, if_false: most });
                    let up = make(f, InstData::Unary { op: UnaryOp::Ceil, arg: limit });
                    Some(make(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: up }))
                }
            };
            below = end.map(|end| (test, end));
        }
        if !u.small {
            if known.is_none() {
                let least = constants.get(f, Type::F64, (-EXACT).to_bits());
                tests.push(make(f, InstData::FloatCmp { cc: FloatCC::Ge, args: [initial, least] }));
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
        if let Some((test, end)) = below {
            f.insts[test.index()] = InstData::IntCmp { cc: IntCC::Slt, args: [counter, end] };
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
        });
        f.blocks[ph.index()].insts.push(br);
        f.blocks[next.index()].insts.push(enter);
        let at = f.layout.iter().position(|&b| b == ph).map_or(f.layout.len(), |k| k + 1);
        f.layout.insert(at, next);
    }
    changed
}
