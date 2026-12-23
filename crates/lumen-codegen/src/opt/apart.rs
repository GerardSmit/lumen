//! What a rare way leads to, apart from what the usual one does.
//!
//! A call that hardly ever runs may write anything. Where the way it is on comes back to the usual one,
//! nothing that was read before is known any more, and the usual way reads and tests it all again. So the
//! ways on from such a call go on in a copy of what follows, itself rare, and only come back where a loop
//! starts: there nothing is known from before anyway. So does a rare way back to before where it came from,
//! as a loop has that is entered anew. A rare way that does neither stays with the one it left: there is one
//! of it for each.

use crate::cfg::{warm_ways, Cfg};
use crate::ir::*;
use crate::licm::make_preheader;
use crate::unroll::copy_blocks;
use crate::version::repair_where;

/// Instructions copied in a function, at most.
const MOST: usize = 8000;

/// Give the ways on from cold blocks that write what usual ones read a copy of the blocks they lead to.
/// The copies of usual ones.
pub(super) fn apart(f: &mut Function, slot: &mut Option<Cfg>) -> Vec<Block> {
    if !f.layout.iter().any(|b| f.blocks[b.index()].cold) {
        return Vec::new();
    }
    f.resolve_aliases();
    let cfg = slot.get_or_insert_with(|| Cfg::new(f));
    let read = read(f, cfg);
    if read.is_empty() {
        return Vec::new();
    }
    let n = f.blocks.len();
    let cold = |b: Block| f.blocks[b.index()].cold;
    let writes = |b: Block| f.blocks[b.index()].insts.iter().any(|&i| f.writes(i).0 & read.0 != 0);
    let back = |b: Block| cfg.succs[b.index()].iter().any(|&s| !cold(s) && cfg.rpo_index[s.index()] <= cfg.rpo_index[b.index()]);
    let writes: Vec<Block> = cfg.rpo.iter().copied().filter(|&b| cold(b) && (writes(b) || back(b))).collect();
    // The blocks that ways go through as they are: where usual ones go back to, those that write, and the rare
    // ones that never come back.
    let mut one = vec![true; n];
    for &b in cfg.rpo.iter().rev() {
        let mut on = cfg.succs[b.index()].iter();
        one[b.index()] = cold(b) && on.all(|&s| cold(s) && one[s.index()]);
    }
    writes.iter().for_each(|b| one[b.index()] = true);
    let mut heads = vec![false; n];
    for &b in &cfg.rpo {
        let back = |&p: &Block| !cold(p) && cfg.rpo_index[p.index()] >= cfg.rpo_index[b.index()];
        heads[b.index()] = b == f.entry() || !cold(b) && cfg.preds[b.index()].iter().any(back);
        one[b.index()] |= heads[b.index()];
    }
    let reached = |from: &mut dyn Iterator<Item = Block>| {
        let mut met = vec![false; n];
        let mut todo: Vec<Block> = from.flat_map(|b| cfg.succs[b.index()].iter().copied()).collect();
        while let Some(b) = todo.pop() {
            if !one[b.index()] && !std::mem::replace(&mut met[b.index()], true) {
                todo.extend(cfg.succs[b.index()].iter().copied());
            }
        }
        met
    };
    let inside = reached(&mut writes.iter().copied());
    let usual = reached(&mut cfg.rpo.iter().copied().filter(|b| heads[b.index()]));
    let region: Vec<Block> = cfg.rpo.iter().copied().filter(|b| inside[b.index()]).collect();
    let size: usize = region.iter().map(|b| f.blocks[b.index()].insts.len()).sum();
    if size > MOST || !region.iter().any(|&b| usual[b.index()] && !cold(b)) {
        return Vec::new();
    }
    let hot: Vec<Block> = region.iter().copied().filter(|&b| !cold(b)).collect();
    // The two ways meet before a loop: what is the same in all of its rounds stays so.
    let entered = |&h: &Block| h != f.entry() && heads[h.index()] && cfg.preds[h.index()].iter().any(|p| inside[p.index()]);
    let entered: Vec<Block> = cfg.rpo.iter().copied().filter(entered).collect();
    for h in entered {
        make_preheader(f, cfg, h, |p| cfg.dominates(h, p));
    }
    let n_old = f.values.len();
    let (twins, vmap) = copy_blocks(f, &region, None);
    for twin in twins.values() {
        f.blocks[twin.index()].cold = true;
    }
    for b in writes {
        let Some(t) = f.terminator(b) else { continue };
        f.insts[t.index()].for_each_successor_mut(|c| c.block = twins.get(&c.block).copied().unwrap_or(c.block));
    }
    f.layout.extend(region.iter().map(|b| twins[b]));
    let now = Cfg::new(f);
    repair_where(f, &now, &region, &vmap, n_old, true);
    f.layout.retain(|&b| now.is_reachable(b));
    *slot = Some(now);
    hot.iter().map(|b| twins[b]).collect()
}

/// [`warm_ways`] once more is known. Where the usual way always comes to one of `copies`, made by [`apart`],
/// what follows there is as usual as what it is a copy of.
pub(super) fn warm(f: &mut Function, cfg: &Cfg, copies: &[Block]) {
    let mut copied = vec![false; f.blocks.len()];
    copies.iter().for_each(|b| copied[b.index()] = true);
    warm_ways(f, cfg, &copied);
    let mut todo: Vec<Block> = copies.iter().copied().filter(|&b| cfg.is_reachable(b) && !f.blocks[b.index()].cold).collect();
    while let Some(b) = todo.pop() {
        for &s in &cfg.succs[b.index()] {
            if copied[s.index()] && std::mem::replace(&mut f.blocks[s.index()].cold, false) {
                todo.push(s);
            }
        }
    }
}

/// The classes of memory that usual blocks read for more than to write it again.
fn read(f: &Function, cfg: &Cfg) -> AliasSet {
    let mut all = 0;
    for &b in cfg.rpo.iter().filter(|b| !f.blocks[b.index()].cold) {
        let insts = &f.blocks[b.index()].insts;
        for (k, &i) in insts.iter().enumerate() {
            let InstData::Load { addr, offset, .. } = *f.inst(i) else { continue };
            let class = f.mem_flags(i).class;
            let again = |&j: &Inst| matches!(*f.inst(j), InstData::Store { addr: a, offset: o, .. } if a == addr && o == offset);
            if class.is_known() && !insts[k + 1..].iter().take(8).any(again) {
                all |= 1 << class.clamped().0;
            }
        }
    }
    AliasSet(all)
}
