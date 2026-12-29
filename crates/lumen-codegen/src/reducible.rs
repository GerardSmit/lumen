//! Irreducible control flow made reducible by splitting nodes: a cycle entered at more than one
//! block (native code that resumes inside an inner loop, say) keeps one entry as its header, and
//! every other entry gets its own copy of the blocks it reaches before the header. The loop
//! passes then see the cycle as a natural loop; the copy runs only from that entry, so it is
//! cold, but for the loops inside it.

use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::opt::const_of;
use lumen_common::fasthash::FastMap;

/// Instructions copied per function at most.
const MAX_COPIED: usize = 6000;

/// Rounds at most: each removes one entry of one cycle.
const MAX_SPLITS: usize = 16;

/// Split entries until every cycle has one, within the budget; whether the function changed.
pub fn split_entries(func: &mut Function) -> bool {
    if func.layout.len() < 3 {
        return false;
    }
    let mut budget = MAX_COPIED;
    let mut changed = false;
    for _ in 0..MAX_SPLITS {
        let cfg = Cfg::new(func);
        let Some(split) = find_split(func, &cfg) else { break };
        let size: usize = split.copied.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
        if size > budget {
            break;
        }
        budget -= size;
        apply(func, &cfg, &split);
        changed = true;
    }
    changed
}

/// Loops at most that get a header of their own for the loop around them.
const MAX_NESTS: usize = 16;

/// Tell a loop from the one around it where both have the same header, as in code that is entered at the
/// header of the inner one: the outer loop gets a block in front of that as its header. Whether there were
/// any.
///
/// The ways back of the inner loop step a number that the others start again, and leave alone one that
/// those change.
pub(crate) fn restore_nests(func: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    let mut changed = false;
    for _ in 0..MAX_NESTS {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        let found = cfg.natural_loops().iter().filter(|lp| lp.latches.len() > 1).find_map(|lp| Some((lp.header, inner_latches(func, lp)?)));
        let Some((h, inner)) = found else { break };
        let preds = cfg.preds[h.index()].to_vec();
        let outer = func.create_block();
        func.blocks[outer.index()].cold = func.blocks[h.index()].cold;
        let args: ValueList = func.blocks[h.index()].params.clone().into_iter().map(|p| {
            let ty = func.value_type(p);
            func.append_block_param(outer, ty)
        }).collect();
        for p in preds.into_iter().filter(|p| !inner.contains(p)) {
            let Some(t) = func.terminator(p) else { continue };
            func.insts[t.index()].for_each_successor_mut(|c| {
                if c.block == h {
                    c.block = outer;
                }
            });
        }
        let on = func.make_inst(InstData::Jump { dest: BlockCall { block: h, args } });
        func.blocks[outer.index()].insts.push(on);
        let at = func.layout.iter().position(|&b| b == h).unwrap_or(func.layout.len());
        func.layout.insert(at, outer);
        *cfg_slot = None;
        changed = true;
    }
    changed
}

/// The latches of `lp` that go back to a loop inside of what the others go back to, if some do.
fn inner_latches(func: &Function, lp: &Loop) -> Option<Vec<Block>> {
    let params = &func.blocks[lp.header.index()].params;
    // What each latch gives each parameter.
    let mut given: Vec<Vec<Value>> = Vec::with_capacity(lp.latches.len());
    for &l in &lp.latches {
        let mut to = func.inst(func.terminator(l)?).successors().into_iter().filter(|c| c.block == lp.header);
        let call = to.next().filter(|_| to.next().is_none())?;
        given.push(call.args.iter().map(|&a| func.resolve(a)).collect());
    }
    (0..params.len()).find_map(|kept| {
        let inside: Vec<bool> = given.iter().map(|args| args[kept] == params[kept]).collect();
        if inside.iter().all(|&i| i) || !inside.contains(&true) {
            return None;
        }
        let counts = |&k: &usize| {
            given.iter().zip(&inside).all(|(args, &inside)| {
                let steps = step_of(func, params[k], args[k]);
                if inside { steps == Some(true) } else { steps.is_none() }
            })
        };
        (0..params.len()).any(|k| counts(&k)).then(|| lp.latches.iter().zip(&inside).filter(|l| *l.1).map(|l| *l.0).collect())
    })
}

/// Whether `next` is a constant more or less than `v`, or `v` itself; none when it is something else.
fn step_of(func: &Function, v: Value, next: Value) -> Option<bool> {
    if next == v {
        return Some(false);
    }
    let ValueDef::Result(i, 0) = func.values[next.index()].def else { return None };
    let InstData::Binary { op, args } = *func.inst(i) else { return None };
    let [a, b] = args.map(|a| func.resolve(a));
    let steps = match op {
        BinaryOp::Iadd | BinaryOp::Fadd => a == v && const_of(func, b).is_some() || b == v && const_of(func, a).is_some(),
        BinaryOp::Isub | BinaryOp::Fsub => a == v && const_of(func, b).is_some(),
        _ => false,
    };
    steps.then_some(true)
}

struct Split {
    /// The entry that gets a copy.
    entry: Block,
    /// The cycle's blocks, by block number.
    cycle: Vec<bool>,
    /// What the entry reaches in the cycle before its header, the entry first.
    copied: Vec<Block>,
}

/// The first cycle, outermost first, with an entry besides its header.
fn find_split(func: &Function, cfg: &Cfg) -> Option<Split> {
    let n = func.blocks.len();
    let entry = func.entry();
    let mut work: Vec<Vec<Block>> = vec![cfg.rpo.clone()];
    while let Some(region) = work.pop() {
        for c in sccs(cfg, n, &region) {
            if c.len() == 1 && !cfg.succs[c[0].index()].contains(&c[0]) {
                continue;
            }
            let mut cycle = vec![false; n];
            for &b in &c {
                cycle[b.index()] = true;
            }
            let outside = |b: Block| {
                cfg.preds[b.index()]
                    .iter()
                    .filter(|&&p| cfg.is_reachable(p) && !cycle[p.index()])
                    .count()
                    + usize::from(b == entry)
            };
            let entries: Vec<Block> = c.iter().copied().filter(|&b| outside(b) > 0).collect();
            // The header: the entry most edges come into (resuming entries have one each), the
            // first in reverse postorder among equals.
            let Some(&h) = entries
                .iter()
                .max_by_key(|&&b| (outside(b), std::cmp::Reverse(cfg.rpo_index[b.index()])))
            else {
                continue;
            };
            if let Some(&t) = entries.iter().find(|&&b| b != h) {
                let mut seen = vec![false; n];
                seen[t.index()] = true;
                let mut copied = vec![t];
                let mut k = 0;
                while k < copied.len() {
                    let b = copied[k];
                    k += 1;
                    for &s in &cfg.succs[b.index()] {
                        if s != h && cycle[s.index()] && !seen[s.index()] {
                            seen[s.index()] = true;
                            copied.push(s);
                        }
                    }
                }
                return Some(Split { entry: t, cycle, copied });
            }
            // One entry: the cycles nested in this one are those without its header.
            if c.len() > 1 {
                work.push(c.into_iter().filter(|&b| b != h).collect());
            }
        }
    }
    None
}

/// Strongly connected components of the graph `blocks` induce (Tarjan, without recursion).
fn sccs(cfg: &Cfg, n: usize, blocks: &[Block]) -> Vec<Vec<Block>> {
    const NONE: u32 = u32::MAX;
    let mut inside = vec![false; n];
    for &b in blocks {
        inside[b.index()] = true;
    }
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on = vec![false; n];
    let mut stack: Vec<Block> = Vec::new();
    let mut out = Vec::new();
    let mut next = 0u32;
    // (block, position in its successor list)
    let mut calls: Vec<(Block, usize)> = Vec::new();
    for &root in blocks {
        if index[root.index()] != NONE {
            continue;
        }
        calls.push((root, 0));
        index[root.index()] = next;
        low[root.index()] = next;
        next += 1;
        stack.push(root);
        on[root.index()] = true;
        while let Some(top) = calls.last_mut() {
            let (v, k) = *top;
            if let Some(&w) = cfg.succs[v.index()].get(k) {
                top.1 += 1;
                if !inside[w.index()] {
                    continue;
                }
                if index[w.index()] == NONE {
                    index[w.index()] = next;
                    low[w.index()] = next;
                    next += 1;
                    stack.push(w);
                    on[w.index()] = true;
                    calls.push((w, 0));
                } else if on[w.index()] {
                    low[v.index()] = low[v.index()].min(index[w.index()]);
                }
                continue;
            }
            calls.pop();
            if let Some(&(u, _)) = calls.last() {
                low[u.index()] = low[u.index()].min(low[v.index()]);
            }
            if low[v.index()] == index[v.index()] {
                let mut c = Vec::new();
                loop {
                    let w = stack.pop().expect("the component is on the stack");
                    on[w.index()] = false;
                    c.push(w);
                    if w == v {
                        break;
                    }
                }
                out.push(c);
            }
        }
    }
    out
}

/// Copy `split.copied` and send the edges into its entry from outside the cycle to the copy.
fn apply(func: &mut Function, cfg: &Cfg, split: &Split) {
    let n_old = func.values.len();
    let mut order = split.copied.clone();
    order.sort_by_key(|b| cfg.rpo_index[b.index()]);
    let mut looped = vec![false; func.blocks.len()];
    for c in sccs(cfg, func.blocks.len(), &order) {
        if c.len() > 1 || cfg.succs[c[0].index()].contains(&c[0]) {
            c.iter().for_each(|b| looped[b.index()] = true);
        }
    }
    let mut twin: FastMap<Block, Block> = FastMap::default();
    for &b in &order {
        let c = func.create_block();
        func.blocks[c.index()].cold = func.blocks[b.index()].cold || !looped[b.index()];
        func.blocks[c.index()].few_trips = func.blocks[b.index()].few_trips;
        func.blocks[c.index()].many_trips = func.blocks[b.index()].many_trips;
        func.blocks[c.index()].trips = func.blocks[b.index()].trips;
        func.blocks[c.index()].leaves = func.blocks[b.index()].leaves;
        twin.insert(b, c);
    }
    let mut vmap: FastMap<Value, Value> = FastMap::default();
    for &b in &order {
        for p in func.blocks[b.index()].params.clone() {
            let ty = func.value_type(p);
            let np = func.append_block_param(twin[&b], ty);
            vmap.insert(p, np);
        }
    }
    // In reverse postorder a definition precedes its uses but those on back edges, which
    // are block arguments of a later block.
    for &b in &order {
        for i in func.blocks[b.index()].insts.clone() {
            let mut data = func.inst(i).clone();
            data.map_args(|a| {
                let a = func.resolve(a);
                vmap.get(&a).copied().unwrap_or(a)
            });
            data.for_each_successor_mut(|c| {
                if let Some(&t) = twin.get(&c.block) {
                    c.block = t;
                }
            });
            let ni = func.make_inst(data);
            func.copy_inst_meta(i, ni);
            func.blocks[twin[&b].index()].insts.push(ni);
            let (old, new) = (func.results(i).to_vec(), func.results(ni).to_vec());
            for (o, nw) in old.into_iter().zip(new) {
                vmap.insert(o, nw);
            }
        }
    }
    let (t, tc) = (split.entry, twin[&split.entry]);
    for &p in &cfg.preds[t.index()] {
        if split.cycle[p.index()] {
            continue;
        }
        let term = func.terminator(p).expect("a predecessor ends in a branch");
        func.insts[term.index()].for_each_successor_mut(|c| {
            if c.block == t {
                c.block = tc;
            }
        });
    }
    func.layout.extend(order.iter().map(|b| twin[b]));
    let updated = Cfg::new(func);
    crate::version::repair(func, &updated, &split.copied, &vmap, n_old);
}
