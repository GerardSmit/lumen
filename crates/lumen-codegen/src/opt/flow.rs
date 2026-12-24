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
    let InstData::Brif { cond, then, else_ } = f.inst(term) else {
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
        let i = f.make_inst(data);
        dest.args[n] = f.results(i)[0];
        f.blocks[b.index()].insts.push(i);
    }
    f.insts[term.index()] = InstData::Jump { dest };
    f.blocks[b.index()].insts.push(term);
    true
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
            let share = f.blocks[next.index()].share;
            let block = &mut f.blocks[b.index()];
            if block.share == 0 {
                block.share = share;
            }
            block.insts.pop();
            block.insts.append(&mut body);
        }
    }
    f.layout.retain(|b| !f.blocks[b.index()].insts.is_empty());
}
