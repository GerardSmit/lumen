//! Integer recurrences over the two edges of a natural loop. Arithmetic is
//! modular. Only a separate no-overflow proof permits using a range.
use super::{const_of, Constants};
use crate::cfg::{Cfg, Loop};
use crate::eval;
use crate::ir::*;

mod counter;
pub(crate) use counter::{follow_small_counters, follow_whole_counters, lacks_door, tested_within, whole_limits};
pub use counter::narrow_float_counters;

#[derive(Clone, Copy)]
pub(crate) struct Edges {
    pub enter: (Block, usize),
    pub back: (Block, usize),
}

impl Edges {
    /// Count edges, not predecessor blocks (two arms may target the same header).
    pub(crate) fn new(f: &Function, cfg: &Cfg, h: Block) -> Option<Self> {
        if h == f.entry() || cfg.preds[h.index()].len() != 2 {
            return None;
        }
        let (mut enter, mut back) = (None, None);
        for &p in &cfg.preds[h.index()] {
            let edge = if cfg.dominates(h, p) {
                &mut back
            } else {
                &mut enter
            };
            for (slot, call) in f.inst(f.terminator(p)?).successors().iter().enumerate() {
                if call.block == h && edge.replace((p, slot)).is_some() {
                    return None;
                }
            }
        }
        Some(Self {
            enter: enter?,
            back: back?,
        })
    }
}

pub(super) fn edge_arg(f: &Function, (p, slot): (Block, usize), index: usize) -> Value {
    f.resolve(f.inst(f.terminator(p).unwrap()).successors()[slot].args[index])
}

/// The constant that `next` is more than `iv`.
pub(crate) fn step(f: &Function, iv: Value, next: Value) -> Option<u64> {
    let ValueDef::Result(i, 0) = f.values[next.index()].def else {
        return None;
    };
    let InstData::Binary { op, args: [a, b] } = *f.inst(i) else {
        return None;
    };
    match op {
        BinaryOp::Iadd if a == iv => const_of(f, b),
        BinaryOp::Iadd if b == iv => const_of(f, a),
        BinaryOp::Isub if a == iv => {
            Some(eval::norm(f.value_type(iv), const_of(f, b)?.wrapping_neg()))
        }
        _ => None,
    }
}

/// A strict upper bound on the continuing edge prevents a unit increment
/// from wrapping. The bound can change on each iteration. A constant bound
/// permits larger steps when even the final increment fits.
fn bounds(
    f: &Function,
    cfg: &Cfg,
    lp: &Loop,
    edges: Edges,
    iv: Value,
    start: u64,
    step: u64,
) -> Option<u64> {
    let h = lp.header;
    let InstData::Brif { cond, then, else_, .. } = f.inst(f.terminator(h)?) else {
        return None;
    };
    let ValueDef::Result(test, 0) = f.values[cond.index()].def else {
        return None;
    };
    let InstData::IntCmp {
        mut cc,
        args: [a, b],
    } = *f.inst(test)
    else {
        return None;
    };
    let limit = if a == iv {
        b
    } else if b == iv {
        cc = cc.swap();
        a
    } else {
        return None;
    };
    let body = match (
        lp.blocks.contains(&then.block),
        lp.blocks.contains(&else_.block),
    ) {
        (true, false) => then.block,
        (false, true) => {
            cc = cc.inverse();
            else_.block
        }
        _ => return None,
    };
    if body != h && (cfg.preds[body.index()] != [h] || !cfg.dominates(body, edges.back.0)) {
        return None;
    }
    let mask = eval::norm(f.value_type(iv), u64::MAX);
    let max = match cc {
        IntCC::Slt => mask >> 1,
        IntCC::Ult => mask,
        _ => return None,
    };
    if start > max || step == 0 {
        return None;
    }
    let limit = const_of(f, limit).unwrap_or(max);
    if limit > max {
        return None;
    }
    if limit <= start {
        return Some(start);
    }
    (limit - 1).checked_add(step).filter(|&last| last <= max)
}

/// Collect bounds, and optionally replace repeated multiplies by updates
/// of a derived induction variable. A fixed per-function budget limits new
/// live ranges. The multiply and both updates use the same integer width.
pub(super) fn analyze(
    f: &mut Function,
    cfg: &Cfg,
    strength: bool,
) -> (Vec<(Value, u64, u64)>, bool) {
    let mut ranges = Vec::new();
    let mut constants = Constants::default();
    let mut budget = if strength { 4 } else { 0 };
    let mut changed = false;
    for lp in cfg.natural_loops() {
        let h = lp.header;
        let Some(edges) = Edges::new(f, cfg, h) else {
            continue;
        };
        let mut candidates = lumen_common::fasthash::FastMap::default();
        for (k, &iv) in f.blocks[h.index()].params.iter().enumerate() {
            if !f.value_type(iv).is_int() {
                continue;
            }
            let Some(start) = const_of(f, edge_arg(f, edges.enter, k)) else {
                continue;
            };
            let Some(delta) = step(f, iv, edge_arg(f, edges.back, k)) else {
                continue;
            };
            if let Some(max) = bounds(f, cfg, lp, edges, iv, start, delta) {
                ranges.push((iv, start, max));
            }
            if budget > 0 {
                candidates.insert(iv, (start, delta));
            }
        }
        if candidates.is_empty() {
            continue;
        }
        for &b in &lp.blocks {
            if budget == 0 {
                break;
            }
            if !cfg.dominates(b, edges.back.0) {
                continue;
            }
            let mut k = 0;
            while k < f.blocks[b.index()].insts.len() && budget > 0 {
                let i = f.blocks[b.index()].insts[k];
                k += 1;
                let InstData::Binary {
                    op: BinaryOp::Imul,
                    args: [a, c],
                } = *f.inst(i)
                else {
                    continue;
                };
                let (iv, scale) = if let Some(n) = const_of(f, c) {
                    (a, n)
                } else if let Some(n) = const_of(f, a) {
                    (c, n)
                } else {
                    continue;
                };
                let Some(&(start, delta)) = candidates.get(&iv) else {
                    continue;
                };
                // LEA or a shift is already cheap.
                if scale.is_power_of_two() || matches!(scale, 0 | 3 | 5 | 9) {
                    continue;
                }
                let ty = f.value_type(iv);
                let initial = constants.get(f, ty, start.wrapping_mul(scale));
                let stride = constants.get(f, ty, delta.wrapping_mul(scale));
                let derived = f.append_block_param(h, ty);
                let update = f.make_inst(InstData::Binary {
                    op: BinaryOp::Iadd,
                    args: [derived, stride],
                });
                let latch = &mut f.blocks[edges.back.0.index()].insts;
                latch.insert(latch.len() - 1, update);
                let next = f.results(update)[0];
                for ((p, slot), arg) in [(edges.enter, initial), (edges.back, next)] {
                    let t = f.terminator(p).unwrap();
                    f.insts[t.index()].successor_mut(slot).args.push(arg);
                }
                f.replace_uses(f.results(i)[0], derived);
                k -= 1;
                f.blocks[b.index()].insts.remove(k);
                budget -= 1;
                changed = true;
            }
        }
    }
    constants.insert(f);
    f.resolve_aliases();
    (ranges, changed)
}
