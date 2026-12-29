//! How often the blocks of loops run at most.
//!
//! A loop ends where it steps an I64 towards a limit that each turn tests. Loops inside of each other may also
//! share a clock: a number that each turn of any of them makes smaller and tests.
use super::const_of;
use super::integers::{reach, Size, SMALL};
use crate::cfg::{Cfg, Loop};
use crate::ir::*;

/// Values looked at for one clock at most.
const MOST_VALUES: usize = 96;
/// Blocks on the way to the end of a loop whose tests are looked at.
const MOST_TESTS: usize = 256;

/// By block, how often it runs at most each time its function does, or each time the loop `within` is entered when
/// it is in there. `Size::MAX` where that is not known.
pub(super) fn times(f: &Function, cfg: &Cfg, within: Option<&Loop>) -> Vec<Size> {
    let mut times = vec![1; f.blocks.len()];
    let loops = cfg.natural_loops();
    // Cycles with several entries are no such loops: what they run is not known, apart from what the loop around
    // them starts again.
    for &b in &cfg.rpo {
        for s in f.successors(b).filter(|s| cfg.rpo_index[s.index()] <= cfg.rpo_index[b.index()] && !cfg.dominates(*s, b)) {
            if within.is_some_and(|l| b == l.header || s == l.header || ![b, s].iter().all(|x| cfg.dominates(l.header, *x) && l.blocks.contains(x))) {
                continue;
            }
            let around = loops.iter().find(|l| [b, s].iter().all(|x| cfg.dominates(l.header, *x) && l.blocks.contains(x)));
            let mut outside = vec![around.is_some(); f.blocks.len()];
            around.iter().flat_map(|l| &l.blocks[1..]).for_each(|b| outside[b.index()] = false);
            let reached = |from: Block, next: &dyn Fn(Block) -> Vec<Block>| {
                let mut seen = outside.clone();
                let mut open = vec![from];
                while let Some(b) = open.pop() {
                    if !std::mem::replace(&mut seen[b.index()], true) {
                        open.extend(next(b));
                    }
                }
                seen
            };
            let (before, behind) = (reached(b, &|b| cfg.preds[b.index()].to_vec()), reached(s, &|b| f.successors(b).collect()));
            for (k, times) in times.iter_mut().enumerate() {
                if before[k] && behind[k] && !outside[k] {
                    *times = Size::MAX;
                }
            }
        }
    }
    let mut done = vec![false; loops.len()];
    for k in (0..loops.len()).rev().filter(|&k| within.is_none_or(|l| l.blocks.contains(&loops[k].header))) {
        if done[k] {
            continue;
        }
        let lp = &loops[k];
        let inside = |l: &Loop| cfg.dominates(lp.header, l.header) && lp.blocks.contains(&l.header);
        let nest: Vec<usize> = (0..=k).filter(|&k| inside(&loops[k])).collect();
        let each = if let Some(turns) = clock(f, cfg, lp, &nest.iter().map(|&k| &loops[k]).collect::<Vec<_>>()) {
            nest.iter().for_each(|&k| done[k] = true);
            // No block runs twice between two turns.
            Some(turns + 1)
        } else {
            let of = |k: usize| counted(f, cfg, lp.header, k, &mut |v| reach(f, cfg, v, 4)).map(|c| c.0);
            (0..f.blocks[lp.header.index()].params.len()).filter_map(of).min()
        };
        for b in &lp.blocks {
            let of = &mut times[b.index()];
            *of = each.map_or(Size::MAX, |n| of.saturating_mul(n));
        }
    }
    times
}

/// What `v` is of another value, which is greater, by a constant.
fn less(f: &Function, v: Value) -> Option<Value> {
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
    match *f.inst(i) {
        InstData::Binary { op: BinaryOp::Isub, args: [x, n] } if const_of(f, n).is_some_and(|n| (1..=SMALL as i64).contains(&(n as i64))) => Some(f.resolve(x)),
        InstData::Binary { op: BinaryOp::Iadd, args: [x, n] } if const_of(f, n).is_some_and(|n| (-(SMALL as i64)..=-1).contains(&(n as i64))) => Some(f.resolve(x)),
        _ => None,
    }
}

/// Whether `v` is less than `of` by constants rather than the same, if it is one of these.
fn falls(f: &Function, mut v: Value, of: Value) -> Option<bool> {
    for n in 0..8 {
        if v == of {
            return Some(n > 0);
        }
        v = less(f, v)?;
    }
    None
}

/// The greatest that any of `from` is, which may be less than what other places give where ways meet.
fn greatest(f: &Function, cfg: &Cfg, from: &[Value]) -> Option<Size> {
    let mut seen: Vec<Value> = Vec::new();
    let mut open = from.to_vec();
    let mut most = 0;
    while let Some(v) = open.pop() {
        if seen.contains(&v) {
            continue;
        }
        if seen.len() == MOST_VALUES {
            return None;
        }
        seen.push(v);
        match f.values[v.index()].def {
            ValueDef::Param(b, k) if b != f.entry() => {
                for &p in &cfg.preds[b.index()] {
                    open.extend(given(f, p, b, k as usize)?);
                }
            }
            _ => match less(f, v) {
                Some(x) => open.push(x),
                None => most = most.max(Some(reach(f, cfg, v, 4)).filter(|&n| n <= SMALL)?),
            },
        }
    }
    Some(most)
}

/// What the ways from `from` to `to` give its parameter `k`.
fn given(f: &Function, from: Block, to: Block, k: usize) -> Option<Vec<Value>> {
    let ways = f.inst(f.terminator(from)?).successors();
    ways.iter().filter(|c| c.block == to).map(|c| c.args.get(k).map(|&v| f.resolve(v))).collect()
}

/// The number that a clock is at in a block, and the loops of the nest, by their place, since whose turn began
/// it has certainly fallen.
type Now = (Value, u64);

/// How many turns the loops of `nest`, which are `lp` and all inside of it, make at most together each time `lp`
/// is entered: when each turn of any of them makes one number smaller, and tests that it is not below a limit.
fn clock(f: &Function, cfg: &Cfg, lp: &Loop, nest: &[&Loop]) -> Option<Size> {
    if nest.len() > 64 {
        return None;
    }
    let params = |b: Block| 0..f.blocks[b.index()].params.len();
    // What the parameter `k` is known to have fallen since when all of `from` give it what falls from the number.
    let fallen = |b: Block, k: usize, from: &[Block], now: &[Option<Now>]| {
        from.iter().try_fold(u64::MAX, |all, &p| {
            let (of, since) = now[cfg.rpo_index[p.index()]]?;
            given(f, p, b, k)?.iter().try_fold(all, |all, &v| falls(f, v, of).map(|steps| all & if steps { u64::MAX } else { since }))
        })
    };
    'clocks: for k in params(lp.header) {
        let clock = f.blocks[lp.header.index()].params[k];
        if f.value_type(clock) != Type::I64 {
            continue;
        }
        // The number, by the place of each block: what it is there never gets greater.
        let mut now: Vec<Option<Now>> = vec![None; cfg.rpo.len()];
        now[cfg.rpo_index[lp.header.index()]] = Some((clock, 0));
        let mut heads = vec![(lp, 0, k)];
        for &b in &lp.blocks[1..] {
            let head = nest.iter().position(|l| l.header == b);
            let from: Vec<Block> = cfg.preds[b.index()].iter().copied().filter(|p| head.is_none_or(|h| !nest[h].latches.contains(p))).collect();
            let steps = |k: usize| head.is_none_or(|h| nest[h].latches.iter().all(|&p| given(f, p, b, k).is_some_and(|vs| vs.iter().all(|&v| less(f, v).is_some()))));
            let own = |steps: &dyn Fn(usize) -> bool| params(b).filter(|&k| steps(k)).find_map(|k| Some((k, fallen(b, k, &from, &now)?)));
            now[cfg.rpo_index[b.index()]] = match (own(&steps).or_else(|| own(&|_| true)), head) {
                (Some((k, mut since)), _) => {
                    if let Some(h) = head {
                        heads.push((nest[h], h, k));
                        since &= !(1 << h);
                    }
                    Some((f.blocks[b.index()].params[k], since))
                }
                (None, Some(_)) => continue 'clocks,
                (None, None) => {
                    let of = |p: &Block| now[cfg.rpo_index[p.index()]];
                    let Some(first) = from.first().and_then(of) else { continue 'clocks };
                    let all = from.iter().try_fold(first, |all, p| of(p).filter(|n| n.0 == all.0).map(|n| (all.0, all.1 & n.1)));
                    match all {
                        Some(all) => Some(all),
                        None => continue 'clocks,
                    }
                }
            };
        }
        let own = nest.iter().position(|l| l.header == lp.header)?;
        heads[0].1 = own;
        // Turns of loops around each other may end with the same number.
        let (mut limit, mut same) = (0, 1);
        for (l, h, k) in heads {
            match fallen(l.header, k, &l.latches, &now) {
                Some(u64::MAX) => {}
                Some(since) if since & 1 << h != 0 => same = nest.len() as Size,
                _ => continue 'clocks,
            }
            for &from in &l.latches {
                let Some(given) = given(f, from, l.header, k) else { continue 'clocks };
                // What is tested is one of the numbers of this turn, or less.
                let on_way = |x: Value| {
                    given.contains(&x) || l.blocks.iter().filter(|&&b| cfg.dominates(b, from)).any(|b| now[cfg.rpo_index[b.index()]].is_some_and(|n| falls(f, x, n.0).is_some()))
                };
                match held(f, cfg, l.header, from, &on_way, false, &mut |v| reach(f, cfg, v, 4)).filter(|&n| n <= SMALL) {
                    Some(n) => limit = limit.max(n),
                    None => continue 'clocks,
                }
            }
        }
        let first: Option<Vec<Vec<Value>>> = cfg.preds[lp.header.index()].iter().filter(|p| !lp.latches.contains(p)).map(|&p| given(f, p, lp.header, k)).collect();
        if let Some(start) = first.and_then(|first| greatest(f, cfg, &first.concat())) {
            return Some((start + limit + 1) * same);
        }
    }
    None
}

/// Of the loop that `b` heads, when its I64 parameter `k` steps by constants towards a limit that each turn tests:
/// how many turns it makes at most each time, and how far from zero the parameter gets. `reach` tells that of
/// other values.
pub(super) fn counted(f: &Function, cfg: &Cfg, b: Block, k: usize, reach: &mut dyn FnMut(Value) -> Size) -> Option<(Size, Size)> {
    let p = f.blocks[b.index()].params[k];
    if f.value_type(p) != Type::I64 {
        return None;
    }
    let (mut least, mut most) = (Size::MAX, 0);
    let (mut up, mut start, mut limit) = (None, 1, 1);
    for &from in &cfg.preds[b.index()] {
        for c in f.inst(f.terminator(from)?).successors().iter().filter(|c| c.block == b) {
            let arg = f.resolve(*c.args.get(k)?);
            if !cfg.dominates(b, from) {
                start = start.max(reach(arg));
                continue;
            }
            let ValueDef::Result(i, 0) = f.values[arg.index()].def else { return None };
            let step = match *f.inst(i) {
                InstData::Binary { op: BinaryOp::Iadd, args: [x, n] } if f.resolve(x) == p => const_of(f, n)? as i64,
                InstData::Binary { op: BinaryOp::Isub, args: [x, n] } if f.resolve(x) == p => (const_of(f, n)? as i64).checked_neg()?,
                _ => return None,
            };
            if step == 0 || *up.get_or_insert(step > 0) != (step > 0) {
                return None;
            }
            (least, most) = (least.min(step.unsigned_abs()), most.max(step.unsigned_abs()));
            limit = limit.max(held(f, cfg, b, from, &|x| x == p || x == arg, step > 0, reach)?);
        }
    }
    up?;
    (start.max(limit).max(most) <= SMALL).then(|| ((start + limit) / least + 2, start.max(limit) + most))
}

/// How far from zero a number that `of` accepts is at most, in the direction `up`, on the way from `latch` to the
/// loop's start `b`.
fn held(f: &Function, cfg: &Cfg, b: Block, latch: Block, of: &dyn Fn(Value) -> bool, up: bool, reach: &mut dyn FnMut(Value) -> Size) -> Option<Size> {
    let mut at = latch;
    for _ in 0..MOST_TESTS {
        if let Some(&InstData::Brif { cond, ref then, ref else_, .. }) = f.terminator(at).map(|t| f.inst(t)) {
            for (to, other, holds) in [(then.block, else_.block, true), (else_.block, then.block, false)] {
                let taken = if at == latch { to == b } else { cfg.preds[to.index()].len() == 1 && cfg.dominates(to, latch) };
                if to == other || !taken {
                    continue;
                }
                let mut all = vec![f.resolve(cond)];
                while let Some(cond) = all.pop() {
                    let ValueDef::Result(i, 0) = f.values[cond.index()].def else { continue };
                    let (cc, x, y) = match *f.inst(i) {
                        InstData::Binary { op, args } if op == if holds { BinaryOp::Band } else { BinaryOp::Bor } && all.len() < 8 => {
                            all.extend(args.map(|a| f.resolve(a)));
                            continue;
                        }
                        InstData::IntCmp { cc, args: [x, y] } => (if holds { cc } else { cc.inverse() }, f.resolve(x), f.resolve(y)),
                        _ => continue,
                    };
                    let (cc, y) = match () {
                        _ if of(x) => (cc, y),
                        _ if of(y) => (cc.swap(), x),
                        _ => continue,
                    };
                    let below = match cc {
                        IntCC::Slt | IntCC::Sle => true,
                        IntCC::Sgt | IntCC::Sge => false,
                        _ => continue,
                    };
                    if below == up {
                        return Some(reach(y));
                    }
                }
            }
        }
        if at == b {
            return None;
        }
        at = cfg.idom[at.index()]?;
    }
    None
}
