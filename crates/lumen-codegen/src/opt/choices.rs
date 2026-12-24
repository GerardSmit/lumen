//! Choices that come out the same in every iteration of a loop: branches on values from outside the
//! loop that only decide which other values from outside it goes on with (the length of what a
//! sequence turned out to be, say). They are made once in front of the loop.

use super::{remove_unreachable, simplify_params};
use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::licm::{existing_preheader, make_preheader};
use crate::version::{def_block, inst_blocks};
use lumen_common::fasthash::FastMap;

/// Choices moved per function, and blocks of one, at most.
const MAX_CHOICES: usize = 16;
const MAX_BLOCKS: usize = 24;

struct Choice {
    header: Block,
    /// The block that starts it, and those that do nothing but choose.
    from: Block,
    blocks: Vec<Block>,
    /// Where all ways meet, and what it gets there: a value that is not chosen, else none.
    to: Block,
    same: Vec<Option<Value>>,
}

/// Move such choices out of the loops of `func`; whether there was one.
pub(super) fn hoist(func: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    let mut changed = false;
    for _ in 0..MAX_CHOICES {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        let loops = cfg.natural_loops();
        if loops.is_empty() {
            break;
        }
        let places = inst_blocks(func);
        // (Inner loops come last.)
        let Some((choice, lp)) = loops.iter().rev().find_map(|lp| Some((find(func, cfg, lp, &places)?, lp))) else { break };
        let within = |b: Block| lp.blocks.contains(&b);
        let front = existing_preheader(func, cfg, choice.header, within).unwrap_or_else(|| make_preheader(func, cfg, choice.header, within));
        apply(func, front, &choice);
        *cfg_slot = None;
        remove_unreachable(func);
        simplify_params(func);
        changed = true;
    }
    changed
}

fn find(func: &Function, cfg: &Cfg, lp: &Loop, places: &[Block]) -> Option<Choice> {
    if func.blocks[lp.header.index()].cold || lp.header == func.entry() || !lp.turns(func) {
        return None;
    }
    let mut inside = vec![false; func.blocks.len()];
    for b in &lp.blocks {
        inside[b.index()] = true;
    }
    let fixed = |v: Value| !def_block(func, places, func.resolve(v)).is_some_and(|b| inside[b.index()]);
    lp.blocks.iter().filter(|b| !func.blocks[b.index()].cold).find_map(|&from| {
        let InstData::Brif { cond, .. } = func.inst(func.terminator(from)?) else { return None };
        if !fixed(*cond) {
            return None;
        }
        let mut blocks: Vec<Block> = Vec::new();
        let mut best = None;
        loop {
            let ways: Vec<BlockCall> = std::iter::once(&from)
                .chain(&blocks)
                .flat_map(|b| func.terminator(*b).map_or_else(Vec::new, |t| func.inst(t).successors().iter().cloned().collect()))
                .filter(|c| !blocks.contains(&c.block))
                .collect();
            let known = |v: Value| fixed(v) || matches!(func.values[func.resolve(v).index()].def, ValueDef::Param(b, _) if blocks.contains(&b));
            let to = ways[0].block;
            if ways.iter().all(|c| c.block == to) && inside[to.index()] && to != lp.header {
                let same = (0..func.blocks[to.index()].params.len())
                    .map(|k| {
                        if ways.iter().all(|c| known(c.args[k])) {
                            return Some(None);
                        }
                        let v = func.resolve(ways[0].args[k]);
                        ways.iter().all(|c| func.resolve(c.args[k]) == v).then_some(Some(v))
                    })
                    .collect::<Option<Vec<_>>>();
                if let Some(same) = same {
                    best = Some((blocks.len(), to, same));
                }
            }
            // The next block that only chooses, reached from these alone.
            let next = ways.iter().map(|c| c.block).find(|&b| {
                let data = &func.blocks[b.index()];
                inside[b.index()]
                    && b != lp.header
                    && b != from
                    && data.insts.len() == 1
                    && cfg.preds[b.index()].iter().all(|p| *p == from || blocks.contains(p))
                    && ways.iter().filter(|c| c.block == b).all(|c| c.args.iter().all(|&a| known(a)))
                    && match func.inst(data.insts[0]) {
                        InstData::Jump { .. } => true,
                        InstData::Brif { cond, .. } => known(*cond) || data.params.contains(&func.resolve(*cond)),
                        _ => false,
                    }
            });
            match next {
                Some(b) if blocks.len() < MAX_BLOCKS => blocks.push(b),
                _ => break,
            }
        }
        let (n, to, same) = best?;
        blocks.truncate(n);
        Some(Choice { header: lp.header, from, blocks, to, same })
    })
}

/// Choose at the end of the block `front`, which only leads into the loop.
fn apply(func: &mut Function, front: Block, choice: &Choice) {
    let Some(enter) = func.blocks[front.index()].insts.pop() else { return };
    let cold = func.blocks[front.index()].cold;
    let mut now: FastMap<Value, Value> = FastMap::default();
    let mut twins: FastMap<Block, Block> = FastMap::default();
    for &b in &choice.blocks {
        let twin = func.create_block();
        func.blocks[twin.index()].cold = cold || func.blocks[b.index()].cold;
        twins.insert(b, twin);
        for p in func.blocks[b.index()].params.clone() {
            let ty = func.value_type(p);
            now.insert(p, func.append_block_param(twin, ty));
        }
    }
    let met = func.create_block();
    func.blocks[met.index()].cold = cold;
    let mut args = Vec::with_capacity(choice.same.len());
    for (k, &p) in func.blocks[choice.to.index()].params.clone().iter().enumerate() {
        args.push(match choice.same[k] {
            Some(v) => v,
            None => {
                let ty = func.value_type(p);
                func.append_block_param(met, ty)
            }
        });
    }
    for (b, twin) in std::iter::once((choice.from, front)).chain(choice.blocks.iter().map(|b| (*b, twins[b]))) {
        let t = func.terminator(b).expect("a loop block ends in a branch");
        let mut data = func.inst(t).clone();
        data.for_each_successor_mut(|c| {
            if c.block == choice.to {
                c.block = met;
                let mut same = choice.same.iter();
                c.args.retain(|_| same.next().is_some_and(Option::is_none));
            } else {
                c.block = twins[&c.block];
            }
        });
        data.map_args(|a| now.get(&a).copied().unwrap_or(a));
        let i = func.make_inst(data);
        func.blocks[twin.index()].insts.push(i);
    }
    func.blocks[met.index()].insts.push(enter);
    let at = func.layout.iter().position(|&b| b == front).map_or(func.layout.len(), |at| at + 1);
    func.layout.splice(at..at, choice.blocks.iter().map(|b| twins[b]).chain([met]));
    let t = func.terminator(choice.from).expect("a loop block ends in a branch");
    func.insts[t.index()] = InstData::Jump { dest: BlockCall { block: choice.to, args: args.into() } };
    // Where the ways met, one of these blocks may have been on all of them.
    for (p, twin) in now {
        func.replace_uses(p, twin);
    }
}
