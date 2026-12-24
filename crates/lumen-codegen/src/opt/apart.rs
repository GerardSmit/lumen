//! What a rare way leads to, apart from what the usual one does.
//!
//! A call that hardly ever runs may write anything. Where the way it is on comes back to the usual one,
//! nothing that was read before is known any more, and the usual way reads and tests it all again. So the
//! ways on from such a call go on in a copy of what follows, itself rare, and only come back where a loop
//! starts: there nothing is known from before anyway. So does a rare way back to before where it came from,
//! as a loop has that is entered anew. A rare way that does neither stays with the one it left: there is one
//! of it for each.
//!
//! Nor does a rare way out of one loop lead into the midst of another, as those of a copy do that go on in the
//! loop it was made of: that one would have two ways in, and be no loop to any pass after this. It ends its round
//! in a copy too, and comes in at the start.

use crate::cfg::{warm_ways, Cfg};
use crate::ir::*;
use crate::licm::make_preheader;
use crate::unroll::copy_blocks;
use crate::version::repair_where;

/// Instructions copied in a function, at most, and no more than half of what it has.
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
    let n = f.blocks.len();
    let cold = |b: Block| f.blocks[b.index()].cold;
    let writes = |b: Block| f.blocks[b.index()].insts.iter().any(|&i| f.writes(i).0 & read.0 != 0);
    let back = |b: Block| cfg.succs[b.index()].iter().any(|&s| !cold(s) && cfg.rpo_index[s.index()] <= cfg.rpo_index[b.index()]);
    let writes: Vec<Block> = cfg.rpo.iter().copied().filter(|&b| !read.is_empty() && cold(b) && (writes(b) || back(b))).collect();
    // The blocks that ways go through as they are: where usual ones go back to, those that write, and the rare
    // ones that never come back.
    let mut one = vec![true; n];
    for &b in cfg.rpo.iter().rev() {
        let mut on = cfg.succs[b.index()].iter();
        one[b.index()] = cold(b) && on.all(|&s| cold(s) && one[s.index()]);
    }
    writes.iter().for_each(|b| one[b.index()] = true);
    let loops = UsualLoops::new(f, cfg);
    let heads = &loops.heads;
    for &b in &cfg.rpo {
        one[b.index()] |= heads[b.index()];
    }
    let amid = loops.entered_amid(f, cfg, &one);
    let reached = |from: &mut dyn Iterator<Item = Block>| {
        let mut met = vec![false; n];
        let mut todo: Vec<Block> = from.collect();
        while let Some(b) = todo.pop() {
            if !one[b.index()] && !std::mem::replace(&mut met[b.index()], true) {
                todo.extend(cfg.succs[b.index()].iter().copied());
            }
        }
        met
    };
    let on = |b: &Block| cfg.succs[b.index()].iter().copied();
    let inside = reached(&mut writes.iter().flat_map(on).chain(amid.iter().map(|&(_, to)| to)));
    let usual = reached(&mut cfg.rpo.iter().filter(|b| heads[b.index()]).flat_map(on));
    let region: Vec<Block> = cfg.rpo.iter().copied().filter(|b| inside[b.index()]).collect();
    let size: usize = region.iter().map(|b| f.blocks[b.index()].insts.len()).sum();
    let most = MOST.min(crate::version::live_insts(f) / 2);
    if size > most || amid.is_empty() && !region.iter().any(|&b| usual[b.index()] && !cold(b)) {
        return Vec::new();
    }
    let hot: Vec<Block> = region.iter().copied().filter(|&b| !cold(b)).collect();
    let entered = |&h: &Block| h != f.entry() && heads[h.index()] && cfg.preds[h.index()].iter().any(|p| inside[p.index()]);
    let entered: Vec<Block> = cfg.rpo.iter().copied().filter(entered).collect();
    let n_old = f.values.len();
    let (twins, vmap) = copy_blocks(f, &region, None);
    for twin in twins.values() {
        f.blocks[twin.index()].cold = true;
    }
    for b in writes {
        let Some(t) = f.terminator(b) else { continue };
        f.insts[t.index()].for_each_successor_mut(|c| c.block = twins.get(&c.block).copied().unwrap_or(c.block));
    }
    for (from, to) in amid {
        let Some(t) = f.terminator(from) else { continue };
        f.insts[t.index()].for_each_successor_mut(|c| if c.block == to { c.block = twins[&to] });
    }
    f.layout.extend(region.iter().map(|b| twins[b]));
    // The two ways meet before a loop: what is the same in all of its rounds stays so.
    let mut now = Cfg::new(f);
    if !entered.is_empty() {
        for h in entered {
            make_preheader(f, &now, h, |p| now.dominates(h, p));
        }
        now = Cfg::new(f);
    }
    repair_where(f, &now, &region, &vmap, n_old, true);
    f.layout.retain(|&b| now.is_reachable(b));
    *slot = Some(now);
    hot.iter().map(|b| twins[b]).collect()
}

/// Sets of loops, by number.
type Loops = u128;

/// The loops that usual blocks make.
struct UsualLoops {
    /// By block: whether a loop starts there, or the function.
    heads: Vec<bool>,
    /// By block: the loops it is in, and the one that starts there.
    of: Vec<Loops>,
    starts: Vec<Loops>,
}

impl UsualLoops {
    fn new(f: &Function, cfg: &Cfg) -> UsualLoops {
        let n = f.blocks.len();
        let usual = |b: Block| !f.blocks[b.index()].cold;
        let mut loops = UsualLoops { heads: vec![false; n], of: vec![0; n], starts: vec![0; n] };
        loops.heads[f.entry().index()] = true;
        // 1 while the ways on from a block are followed, 2 after that.
        let mut state = vec![0u8; n];
        let mut roots = vec![false; n];
        let mut backs: Vec<(Block, Block)> = Vec::new();
        let mut path: Vec<(Block, usize)> = Vec::new();
        for &root in cfg.rpo.iter().filter(|&&b| usual(b)) {
            if state[root.index()] != 0 {
                continue;
            }
            roots[root.index()] = true;
            state[root.index()] = 1;
            path.push((root, 0));
            while let Some((b, k)) = path.last_mut() {
                let b = *b;
                let Some(&s) = cfg.succs[b.index()].get(*k) else {
                    state[b.index()] = 2;
                    path.pop();
                    continue;
                };
                *k += 1;
                match state[s.index()] {
                    0 if usual(s) => {
                        state[s.index()] = 1;
                        path.push((s, 0));
                    }
                    1 => {
                        loops.heads[s.index()] = true;
                        backs.push((s, b));
                    }
                    _ => {}
                }
            }
        }
        backs.sort_by_key(|&(h, _)| cfg.rpo_index[h.index()]);
        for (k, all) in backs.chunk_by(|a, b| a.0 == b.0).take(Loops::BITS as usize).enumerate() {
            let (h, bit) = (all[0].0, 1 << k);
            let mut body = vec![h];
            let mut seen = vec![false; n];
            seen[h.index()] = true;
            let mut todo: Vec<Block> = all.iter().map(|&(_, latch)| latch).collect();
            while let Some(b) = todo.pop() {
                if usual(b) && !std::mem::replace(&mut seen[b.index()], true) {
                    body.push(b);
                    todo.extend(cfg.preds[b.index()].iter().copied());
                }
            }
            // One that usual ways come into elsewhere too has no start.
            if body.iter().all(|&b| b == h || !roots[b.index()]) {
                body.iter().for_each(|b| loops.of[b.index()] |= bit);
                loops.starts[h.index()] |= bit;
            }
        }
        loops
    }

    /// The ways from usual blocks to rare ones that come into a loop amid its round, or share the rest of their
    /// way with one that never left it. A way ends for this where one of `ends` is.
    fn entered_amid(&self, f: &Function, cfg: &Cfg, ends: &[bool]) -> Vec<(Block, Block)> {
        let n = f.blocks.len();
        let rare = |b: Block| f.blocks[b.index()].cold && !ends[b.index()];
        // By rare block: the loops that ways to it come out of, those that ways from it lead to, and those of
        // them that the ways may not lead to from outside.
        let (mut from, mut to, mut amid) = (vec![0; n], vec![0; n], vec![0; n]);
        loop {
            let mut changed = false;
            for &b in cfg.rpo.iter().filter(|&&b| rare(b)) {
                let of = |p: &Block| if rare(*p) { from[p.index()] } else { self.of[p.index()] };
                let all = cfg.preds[b.index()].iter().fold(0, |all, p| all | of(p));
                changed |= std::mem::replace(&mut from[b.index()], all) != all;
            }
            if !changed {
                break;
            }
        }
        loop {
            let mut changed = false;
            for &b in cfg.rpo.iter().rev().filter(|&&b| rare(b)) {
                let (mut on, mut within): (Loops, Loops) = (0, 0);
                for &s in &cfg.succs[b.index()] {
                    if rare(s) {
                        on |= to[s.index()];
                        within |= amid[s.index()];
                    } else {
                        on |= self.of[s.index()];
                        within |= self.of[s.index()] & !self.starts[s.index()];
                    }
                }
                within |= on & from[b.index()];
                changed |= std::mem::replace(&mut to[b.index()], on) != on;
                changed |= std::mem::replace(&mut amid[b.index()], within) != within;
            }
            if !changed {
                break;
            }
        }
        let usual = cfg.rpo.iter().filter(|b| !f.blocks[b.index()].cold);
        usual
            .flat_map(|&b| cfg.succs[b.index()].iter().map(move |&s| (b, s)))
            .filter(|&(b, s)| rare(s) && amid[s.index()] & !self.of[b.index()] != 0)
            .collect()
    }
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
