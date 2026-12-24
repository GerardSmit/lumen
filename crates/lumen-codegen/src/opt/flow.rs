//! Final control-flow cleanup. Run after loop transforms and scheduling so
//! dedicated preheaders and exit stubs can serve the optimizing passes first.
use super::{Cfg, OptLevel};
use crate::ir::*;

/// Resolve forwarding chains in reverse postorder. Keep a backwards edge
/// intact (including an empty infinite loop), and do not duplicate large
/// argument lists into branch tables. The forwarded block has no parameters
/// or definitions, so its outgoing arguments are available at every caller.
fn thread_jumps(f: &mut Function, cfg: &Cfg) {
    let mut through = Vec::new();
    for &b in cfg.rpo.iter().rev() {
        let block = &f.blocks[b.index()];
        let &[t] = block.insts.as_slice() else {
            continue;
        };
        if !block.params.is_empty() || b == f.entry() {
            continue;
        }
        let InstData::Jump { dest } = f.inst(t) else {
            continue;
        };
        if cfg.rpo_index[dest.block.index()] <= cfg.rpo_index[b.index()]
            || (block.cold && !f.blocks[dest.block.index()].cold)
        {
            continue;
        }
        if through.is_empty() {
            through.resize(f.blocks.len(), None);
        }
        let last = through[dest.block.index()].unwrap_or(t);
        let InstData::Jump { dest } = f.inst(last) else {
            unreachable!()
        };
        if !dest.args.is_empty() {
            let &[pred] = &cfg.preds[b.index()] else {
                continue;
            };
            if dest.args.len() > 8
                || matches!(
                    f.inst(f.terminator(pred).unwrap()),
                    InstData::BrTable { .. }
                )
            {
                continue;
            }
        }
        through[b.index()] = Some(last);
    }
    if through.is_empty() {
        return;
    }
    for &b in &cfg.rpo {
        if through[b.index()].is_some() {
            f.blocks[b.index()].insts.clear();
            continue;
        }
        let Some(t) = f.terminator(b) else { continue };
        for slot in 0..f.inst(t).successors().len() {
            let edge = f.inst(t).successors()[slot].block;
            if let Some(last) = through[edge.index()] {
                let InstData::Jump { dest } = f.inst(last) else {
                    unreachable!()
                };
                *f.insts[t.index()].successor_mut(slot) = dest.clone();
            }
        }
    }
}

/// How many instructions [`stronger_first`] moves ahead of a branch.
const AHEAD: usize = 6;

/// The number that is no NaN when `v` is true; its bits, where `v` compares those.
fn no_nan(f: &Function, v: Value) -> Option<Value> {
    let made = |v: Value| match f.values[f.resolve(v).index()].def {
        ValueDef::Result(i, 0) => Some(f.inst(i)),
        _ => None,
    };
    let bits = |v: Value| match made(v) {
        Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) => f.resolve(arg),
        _ => f.resolve(v),
    };
    match *made(v)? {
        InstData::FloatCmp { cc: FloatCC::Eq, args: [a, b] } if f.resolve(a) == f.resolve(b) => Some(bits(a)),
        // Doubled, the greatest number is that of infinity.
        InstData::IntCmp { cc: IntCC::Ult, args: [a, b] } if super::const_of(f, b).is_some_and(|k| k > f64::INFINITY.to_bits() << 1) => match *made(a)? {
            InstData::Binary { op: BinaryOp::Iadd, args: [x, y] } if f.value_type(x) == Type::I64 && f.resolve(x) == f.resolve(y) => Some(f.resolve(x)),
            _ => None,
        },
        _ => None,
    }
}

/// Where a test that a value is no NaN is followed by one that no NaN passes, make that one alone, and find
/// out which it was where it fails.
pub(super) fn stronger_first(f: &mut Function, cfg: &Cfg) -> bool {
    let mut changed = false;
    for &b in &cfg.rpo {
        let Some(t) = f.terminator(b).filter(|_| !f.blocks[b.index()].cold) else { continue };
        let InstData::Brif { cond, ref then, ref else_, .. } = *f.inst(t) else { continue };
        let (next, nan) = (then.clone(), else_.clone());
        let n = next.block;
        if !next.args.is_empty() || n == nan.block || cfg.preds[n.index()] != [b] || !f.blocks[nan.block.index()].cold {
            continue;
        }
        let Some(x) = no_nan(f, cond) else { continue };
        let Some((&end, body)) = f.blocks[n.index()].insts.split_last() else { continue };
        let InstData::Brif { cond: second, then: ref yes, ref else_, .. } = *f.inst(end) else { continue };
        let calm = |&i: &Inst| match f.inst(i) {
            InstData::Convert { op, .. } => !matches!(op, ConvOp::ToSint | ConvOp::ToUint),
            InstData::Binary { op, .. } => !matches!(op, BinaryOp::Sdiv | BinaryOp::Udiv | BinaryOp::Srem | BinaryOp::Urem),
            d => d.is_pure(),
        };
        if body.len() > AHEAD || !f.blocks[else_.block.index()].cold || !body.iter().all(calm) {
            continue;
        }
        let ordered = match f.values[f.resolve(second).index()].def {
            ValueDef::Result(i, 0) => match *f.inst(i) {
                InstData::FloatCmp { cc, args } if cc != FloatCC::Ne => args.iter().any(|&a| {
                    let a = f.resolve(a);
                    a == x || matches!(f.values[a.index()].def, ValueDef::Result(i, 0) if matches!(*f.inst(i), InstData::Convert { op: ConvOp::Bitcast, arg, .. } if f.resolve(arg) == x))
                }),
                _ => false,
            },
            _ => false,
        };
        if !ordered {
            continue;
        }
        let (yes, no) = (yes.clone(), else_.clone());
        let which = f.create_block();
        f.blocks[which.index()].cold = true;
        let tell = f.make_inst(InstData::Brif { cond, then: no, else_: nan, odds: Odds::default() });
        f.blocks[which.index()].insts.push(tell);
        f.layout.push(which);
        let mut moved = std::mem::take(&mut f.blocks[n.index()].insts);
        moved.pop();
        let insts = &mut f.blocks[b.index()].insts;
        insts.pop();
        insts.append(&mut moved);
        insts.push(end);
        f.insts[end.index()] = InstData::Brif { cond: second, then: yes, else_: BlockCall { block: which, args: ValueList::new() }, odds: Odds::default() };
        f.layout.retain(|&l| l != n);
        changed = true;
        // (What follows in `b` now is seen the next time.)
    }
    changed
}

/// A tiny integer arm safe to evaluate unconditionally. No loads,
/// conversions, divisions, calls, cold paths or loop backedges.
fn arm<'a>(f: &'a Function, cfg: &Cfg, head: Block, edge: &BlockCall) -> Option<&'a BlockCall> {
    let b = edge.block;
    let data = &f.blocks[b.index()];
    if b == f.entry()
        || !edge.args.is_empty()
        || data.cold
        || cfg.preds[b.index()] != [head]
        || cfg.rpo_index[b.index()] <= cfg.rpo_index[head.index()]
    {
        return None;
    }
    let (&last, body) = data.insts.split_last()?;
    let InstData::Jump { dest } = f.inst(last) else {
        return None;
    };
    if body.len() > 2 || cfg.rpo_index[dest.block.index()] <= cfg.rpo_index[b.index()] {
        return None;
    }
    use BinaryOp::*;
    for &i in body {
        if !matches!(
            f.inst(i),
            InstData::Iconst { .. }
                | InstData::IntCmp { .. }
                | InstData::Binary {
                    op: Iadd | Isub | Band | Bor | Bxor,
                    ..
                }
        ) {
            return None;
        }
    }
    Some(dest)
}

/// Replace edges to one join with a single jump and at most one integer
/// select. Only Speed may execute additional work on a formerly untaken arm.
fn select(f: &mut Function, cfg: &Cfg, b: Block, term: Inst, speed: bool) -> bool {
    let InstData::Brif { cond, then, else_, .. } = f.inst(term) else {
        return false;
    };
    let (a, c) = if then.block == else_.block {
        (then, else_)
    } else if speed {
        match (arm(f, cfg, b, then), arm(f, cfg, b, else_)) {
            (Some(x), _) if x.block == else_.block => (x, else_),
            (_, Some(y)) if y.block == then.block => (then, y),
            (Some(x), Some(y)) if x.block == y.block => (x, y),
            _ => return false,
        }
    } else {
        return false;
    };
    let mut pick = None;
    for (n, (&x, &y)) in a.args.iter().zip(&c.args).enumerate() {
        if x == y {
            continue;
        }
        if pick.is_some() || !f.value_type(x).is_int() {
            return false;
        }
        pick = Some((
            n,
            InstData::Select {
                cond: *cond,
                if_true: x,
                if_false: y,
            },
        ));
    }
    let mut dest = a.clone();
    let arms = [then.block, else_.block];
    f.blocks[b.index()].insts.pop();
    for child in arms {
        if child != dest.block {
            let mut body = std::mem::take(&mut f.blocks[child.index()].insts);
            body.pop();
            f.blocks[b.index()].insts.append(&mut body);
        }
    }
    if let Some((n, data)) = pick {
        dest.args[n] = match super::truth_of(f, &data) {
            Some(v) => v,
            None => {
                let i = f.make_inst(data);
                f.blocks[b.index()].insts.push(i);
                f.results(i)[0]
            }
        };
    }
    f.insts[term.index()] = InstData::Jump { dest };
    f.blocks[b.index()].insts.push(term);
    true
}

/// Put the blocks that only one other goes to, and always, behind the code of that one. Whether there were
/// any: `cfg_slot` has nothing then.
pub(super) fn straighten(f: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(f));
    let mut changed = false;
    for &b in &cfg.rpo {
        while let Some(InstData::Jump { dest }) = f.terminator(b).map(|t| f.inst(t).clone()) {
            let next = dest.block;
            if next == b || next == f.entry() || cfg.preds[next.index()].len() != 1 || f.blocks[next.index()].cold != f.blocks[b.index()].cold {
                break;
            }
            for (p, a) in f.blocks[next.index()].params.clone().into_iter().zip(dest.args) {
                f.replace_uses(p, a);
            }
            let mut body = std::mem::take(&mut f.blocks[next.index()].insts);
            f.blocks[next.index()].params.clear();
            let insts = &mut f.blocks[b.index()].insts;
            insts.pop();
            insts.append(&mut body);
            changed = true;
        }
    }
    if changed {
        f.layout.retain(|b| !f.blocks[b.index()].insts.is_empty());
        f.resolve_aliases();
    } else {
        *cfg_slot = Some(cfg);
    }
    changed
}

/// Count the surviving incoming edges as we rewrite the branches. This
/// lets us coalesce whole straight-line chains without rebuilding dominance.
pub(super) fn simplify(f: &mut Function, cfg: &Cfg, level: OptLevel) {
    thread_jumps(f, cfg);
    let mut incoming = vec![0u8; f.blocks.len()];
    let mut folded = false;
    for &b in &cfg.rpo {
        let Some(t) = f.terminator(b) else { continue };
        folded |= select(f, cfg, b, t, level == OptLevel::Speed);
        for dest in f.inst(t).successors() {
            let count = &mut incoming[dest.block.index()];
            *count = count.saturating_add(1);
        }
    }
    if folded {
        super::simplify_params(f);
    }
    for &b in &cfg.rpo {
        while let Some(t) = f.terminator(b) {
            let InstData::Jump { dest } = f.inst(t) else {
                break;
            };
            let next = dest.block;
            if !dest.args.is_empty()
                || incoming[next.index()] != 1
                || next == f.entry()
                || next == b
                || f.blocks[next.index()].cold
                || f.blocks[next.index()].insts.is_empty()
            {
                break;
            }
            let mut body = std::mem::take(&mut f.blocks[next.index()].insts);
            let block = &mut f.blocks[b.index()];
            block.insts.pop();
            block.insts.append(&mut body);
        }
    }
    f.layout.retain(|b| !f.blocks[b.index()].insts.is_empty());
}
