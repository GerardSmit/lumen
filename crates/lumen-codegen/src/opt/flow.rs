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

fn made(f: &Function, v: Value) -> Option<&InstData> {
    match f.values[f.resolve(v).index()].def {
        ValueDef::Result(i, 0) => Some(f.inst(i)),
        _ => None,
    }
}

/// What a number has its bits from.
fn bits(f: &Function, v: Value) -> Value {
    match made(f, v) {
        Some(&InstData::Convert { op: ConvOp::Bitcast, arg, .. }) => f.resolve(arg),
        _ => f.resolve(v),
    }
}

/// The number that is a NaN when `v` is false; its bits, where `v` compares those. With `alone`, it is none when `v` is
/// true.
fn no_nan(f: &Function, v: Value, alone: bool) -> Option<Value> {
    // Doubled, the greatest number is that of infinity.
    const FIRST: u64 = (f64::INFINITY.to_bits() << 1) + 1;
    match *made(f, v)? {
        InstData::FloatCmp { cc: FloatCC::Eq, args: [a, b] } if f.resolve(a) == f.resolve(b) => Some(bits(f, a)),
        // Some tests let through the NaN of numbers.
        InstData::IntCmp { cc: IntCC::Ult, args: [a, b] } if super::const_of(f, b).is_some_and(|k| if alone { k == FIRST } else { k >= FIRST }) => match *made(f, a)? {
            InstData::Binary { op: BinaryOp::Iadd, args: [x, y] } if f.value_type(x) == Type::I64 && f.resolve(x) == f.resolve(y) => Some(f.resolve(x)),
            _ => None,
        },
        _ => None,
    }
}

/// What a value is when it fails a test.
#[derive(Clone, Copy)]
enum Failing {
    Nan,
    /// One of the words from the first to the last.
    Words(u64, u64),
}

/// The value that a branch looks at which goes on when `cond` is `goes`, and what that value may be when it does not.
fn failing(f: &Function, cond: Value, goes: bool) -> Option<(Value, Failing)> {
    if let Some(x) = no_nan(f, cond, false).filter(|_| goes) {
        return Some((x, Failing::Nan));
    }
    let (cc, [x, k]) = match *made(f, cond)? {
        InstData::IntCmp { cc, args } => (cc, args),
        InstData::Binary { op, args: [a, b] } if op == if goes { BinaryOp::Band } else { BinaryOp::Bor } && [a, b].iter().all(|&v| matches!(made(f, v), Some(InstData::IntCmp { .. }))) => {
            // (Those between the two are taken in, which is right as well.)
            return match (failing(f, a, goes)?, failing(f, b, goes)?) {
                ((x, Failing::Words(p, q)), (y, Failing::Words(r, s))) if x == y => Some((x, Failing::Words(p.min(r), q.max(s)))),
                _ => None,
            };
        }
        _ => return None,
    };
    let (x, k) = (f.resolve(x), super::const_of(f, k)?);
    if f.value_type(x) != Type::I64 {
        return None;
    }
    let (first, last) = match if goes { cc } else { cc.inverse() } {
        IntCC::Ne => match made(f, x) {
            // Bits set before make several words one.
            Some(&InstData::Binary { op: BinaryOp::Bor, args: [y, set] }) if super::const_of(f, set).is_some_and(|set| set & !k == 0) => {
                return Some((f.resolve(y), Failing::Words(k & !super::const_of(f, set)?, k)));
            }
            _ => (k, k),
        },
        IntCC::Uge => (0, k.checked_sub(1)?),
        IntCC::Ugt => (0, k),
        IntCC::Ult => (k, u64::MAX),
        IntCC::Ule => (k.checked_add(1)?, u64::MAX),
        _ => return None,
    };
    Some((x, Failing::Words(first, last)))
}

/// Whether a branch that goes on when `cond` is `goes` never does with `x` one of the `failing`.
fn also_fails(f: &Function, cond: Value, goes: bool, x: Value, failing: Failing) -> bool {
    let nan = |w: u64| w & i64::MAX as u64 > f64::INFINITY.to_bits();
    let no_numbers = match failing {
        Failing::Nan => true,
        Failing::Words(first, last) => nan(first) && nan(last) && first >> 63 == last >> 63,
    };
    match (made(f, cond), failing) {
        (Some(InstData::FloatCmp { cc, args }), _) => goes && *cc != FloatCC::Ne && no_numbers && args.iter().any(|&a| bits(f, a) == x),
        (Some(_), _) if goes && no_numbers && no_nan(f, cond, true) == Some(x) => true,
        (Some(&InstData::IntCmp { cc, args: [a, k] }), Failing::Words(first, last)) => {
            let Some(k) = super::const_of(f, k) else { return false };
            let cc = if goes { cc } else { cc.inverse() };
            if f.resolve(a) != x {
                return cc == IntCC::Eq
                    && matches!(made(f, a), Some(&InstData::Binary { op: BinaryOp::Ushr, args: [y, by] })
                        if f.resolve(y) == x && super::const_of(f, by).is_some_and(|by| by < 64 && !(first >> by..=last >> by).contains(&k)));
            }
            match cc {
                IntCC::Eq => !(first..=last).contains(&k),
                IntCC::Uge => last < k,
                IntCC::Ugt => last <= k,
                IntCC::Ult => first >= k,
                IntCC::Ule => first > k,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Where a test is followed by another one that what fails the first never passes, make that one alone, and find
/// out which it was where it fails.
pub(super) fn stronger_first(f: &mut Function, cfg: &Cfg) -> bool {
    // The rare way of a branch, and whether the other one is taken when its condition is true.
    let rare = |f: &Function, t: Inst| match f.inst(t) {
        InstData::Brif { cond, then, else_, .. } => match (f.blocks[then.block.index()].cold, f.blocks[else_.block.index()].cold) {
            (false, true) => Some((*cond, true, then.clone(), else_.clone())),
            (true, false) => Some((*cond, false, else_.clone(), then.clone())),
            _ => None,
        },
        _ => None,
    };
    let mut changed = false;
    // The last ones first: a test may be the weaker one of the next, which is then alone with the one after that.
    for &b in cfg.rpo.iter().rev() {
        let Some(t) = f.terminator(b).filter(|_| !f.blocks[b.index()].cold) else { continue };
        let Some((cond, goes, next, first)) = rare(f, t) else { continue };
        let n = next.block;
        if !next.args.is_empty() || cfg.preds[n.index()] != [b] {
            continue;
        }
        let Some((x, what)) = failing(f, cond, goes) else { continue };
        let Some((&end, body)) = f.blocks[n.index()].insts.split_last() else { continue };
        let calm = |&i: &Inst| match f.inst(i) {
            InstData::Convert { op, .. } => !matches!(op, ConvOp::ToSint | ConvOp::ToUint),
            InstData::Binary { op, .. } => !matches!(op, BinaryOp::Sdiv | BinaryOp::Udiv | BinaryOp::Srem | BinaryOp::Urem),
            d => d.is_pure(),
        };
        if body.len() > AHEAD || !body.iter().all(calm) {
            continue;
        }
        let Some((stronger, on, _, second)) = rare(f, end).filter(|r| also_fails(f, r.0, r.1, x, what)) else { continue };
        let which = f.create_block();
        f.blocks[which.index()].cold = true;
        let (then, else_) = if goes { (second, first) } else { (first, second) };
        let tell = f.make_inst(InstData::Brif { cond, then, else_, odds: Odds::default() });
        f.blocks[which.index()].insts.push(tell);
        f.layout.push(which);
        let mut moved = std::mem::take(&mut f.blocks[n.index()].insts);
        let insts = &mut f.blocks[b.index()].insts;
        insts.pop();
        insts.append(&mut moved);
        debug_assert!(matches!(f.inst(end), InstData::Brif { cond, .. } if *cond == stronger));
        *f.insts[end.index()].successor_mut(usize::from(on)) = BlockCall { block: which, args: ValueList::new() };
        f.layout.retain(|&l| l != n);
        changed = true;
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
