//! Full unrolling of small loops with a constant trip count.
//!
//! A loop qualifies when its header `H` has exactly one entering edge and one back edge, ends in
//! `brif(cmp(p, c))` with one target outside the loop (the exit `X`, whose only predecessor is
//! `H`), and `p` is a header parameter that enters as a constant and steps by a constant add or
//! subtract on the back edge. Evaluating the test from the constant start gives the trip count
//! `n`; when `n` is small and the copies fit the size budget, the loop's region — every block `H`
//! dominates except the code after the exit — is cloned `n + 1` times. Copy `k`'s back edge
//! enters copy `k + 1`; copy `k < n` branches straight into its body, copy `n` straight to `X`.
//! The original loop becomes unreachable. Side exits (breaks, returns, deopt exits) stay in each
//! copy with that copy's values. Later passes fold the now-constant induction values.

use crate::cfg::{rare_in_loop, Cfg, Loop};
use crate::eval;
use crate::ir::*;
use crate::version::repair;
use lumen_common::fasthash::FastMap;
use std::collections::HashMap;

/// Iterations beyond which a loop is not unrolled.
pub const MAX_TRIPS: u64 = 8;
/// Instructions (all copies together) beyond which a loop is not unrolled.
pub const MAX_INSTS: usize = 600;
/// Loops unrolled per function at most.
const MAX_LOOPS: usize = 4;
/// Instructions of all copies of the iterations of a loop put before it, at most.
const MAX_PEELED: usize = 1000;
/// Instructions up to the tests that end such a loop, at most, jumps apart.
const MAX_TO_END: usize = 48;

/// Put as many iterations as a loop always runs ([`BlockData::trips`]) before it, without its rare
/// blocks: those go on in the loop itself, which then rarely runs. What an iteration reads by the
/// number of it is then read at a known place, and what each one checks is checked once.
pub(crate) fn peel(func: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    let mut peeled = 0;
    while peeled < MAX_LOOPS {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        let loops = cfg.natural_loops();
        let found = loops.iter().find_map(|lp| {
            let h = lp.header;
            let trips = func.blocks[h.index()].trips as usize;
            let nests = |outer: &Loop, inner: &Loop| outer.header != inner.header && outer.blocks.contains(&inner.header);
            if trips == 0 || loops.iter().any(|i| nests(lp, i)) {
                return None;
            }
            let rare = rare_in_loop(func, cfg, lp);
            let hot: Vec<Block> = lp.blocks.iter().copied().filter(|b| !rare[b.index()]).collect();
            let size: usize = hot.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
            let again = |b: &Block| func.terminator(*b).is_some_and(|t| func.inst(t).successors().iter().any(|c| c.block == h));
            (!rare[h.index()] && size * trips <= MAX_PEELED && hot.iter().any(again)).then(|| (h, trips, lp.blocks.clone(), hot))
        });
        let Some((h, trips, blocks, hot)) = found else { break };
        let end = way_to_end(func, h, &blocks, &hot);
        let tests: Vec<Block> = end.iter().flatten().copied().filter(|&b| ends(func, &blocks, b)).collect();
        for _ in 0..trips {
            peel_one(func, cfg_slot, h, &blocks, &hot, &tests);
        }
        if let Some(end) = end {
            peel_one(func, cfg_slot, h, &blocks, &end, &[]);
        }
        for b in blocks {
            (func.blocks[b.index()].cold, func.blocks[b.index()].second) = (true, 0);
        }
        func.blocks[h.index()].trips = 0;
        peeled += 1;
    }
    peeled != 0
}

/// Whether `b` may end the loop of `blocks` other than on a rare way.
fn ends(func: &Function, blocks: &[Block], b: Block) -> bool {
    func.terminator(b).is_some_and(|t| func.inst(t).successors().iter().any(|c| !blocks.contains(&c.block) && !func.blocks[c.block.index()].cold))
}

/// The blocks from `h` up to the tests that end the loop, when an iteration comes to one whatever is
/// decided before it.
fn way_to_end(func: &Function, h: Block, blocks: &[Block], hot: &[Block]) -> Option<Vec<Block>> {
    let mut way = vec![h];
    let mut tests = false;
    let mut size = 0;
    let mut at = 0;
    while at < way.len() {
        let b = way[at];
        at += 1;
        size += func.blocks[b.index()].insts.len() - 1;
        if size > MAX_TO_END {
            return None;
        }
        let succs = func.inst(func.terminator(b)?).successors();
        if ends(func, blocks, b) {
            tests = true;
            continue;
        }
        for c in succs.iter().filter(|c| hot.contains(&c.block)) {
            if c.block == h {
                return None;
            }
            if !way.contains(&c.block) {
                way.push(c.block);
            }
        }
    }
    tests.then(|| hot.iter().copied().filter(|b| way.contains(b)).collect())
}

/// Enter the loop at `h` behind a copy of one iteration's `hot` blocks, in which the `tests` rarely end
/// the loop.
pub(crate) fn peel_one(func: &mut Function, cfg_slot: &mut Option<Cfg>, h: Block, blocks: &[Block], hot: &[Block], tests: &[Block]) {
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let n_old = func.values.len();
    let (twins, vmap) = copy_blocks(func, hot, Some(h));
    for b in tests {
        let Some(t) = func.terminator(twins[b]) else { continue };
        for slot in 0..func.inst(t).successors().len() {
            let to = func.inst(t).successors()[slot].clone();
            if blocks.contains(&to.block) || func.blocks[to.block.index()].cold || twins.values().any(|&t| t == to.block) {
                continue;
            }
            let way = func.create_block();
            func.blocks[way.index()].cold = true;
            let jump = func.make_inst(InstData::Jump { dest: to });
            func.blocks[way.index()].insts.push(jump);
            func.layout.push(way);
            *func.insts[t.index()].successor_mut(slot) = BlockCall { block: way, args: ValueList::new() };
        }
    }
    for &p in cfg.preds[h.index()].iter().filter(|p| !blocks.contains(p)) {
        let Some(t) = func.terminator(p) else { continue };
        func.insts[t.index()].for_each_successor_mut(|c| {
            if c.block == h {
                c.block = twins[&h];
            }
        });
    }
    let at = func.layout.iter().position(|&b| b == h).unwrap_or(func.layout.len());
    func.layout.splice(at..at, hot.iter().map(|b| twins[b]));
    let updated = Cfg::new(func);
    repair(func, &updated, blocks, &vmap, n_old);
    *cfg_slot = Some(updated);
}

/// Copies of the `hot` blocks, which go on in each other where the originals do, but in `keep` itself,
/// and the copy of each of their values. They are not in the layout.
pub(crate) fn copy_blocks(func: &mut Function, hot: &[Block], keep: Option<Block>) -> (FastMap<Block, Block>, FastMap<Value, Value>) {
    let twins: FastMap<Block, Block> = hot.iter().map(|&b| (b, func.create_block())).collect();
    let mut vmap: FastMap<Value, Value> = FastMap::default();
    for b in hot {
        for p in func.blocks[b.index()].params.clone() {
            let ty = func.value_type(p);
            vmap.insert(p, func.append_block_param(twins[b], ty));
        }
    }
    for b in hot {
        for i in func.blocks[b.index()].insts.clone() {
            let mut data = func.inst(i).clone();
            data.map_args(|a| vmap.get(&a).copied().unwrap_or(a));
            data.for_each_successor_mut(|c| {
                if Some(c.block) != keep {
                    c.block = twins.get(&c.block).copied().unwrap_or(c.block);
                }
            });
            let copy = func.make_inst(data);
            func.copy_inst_meta(i, copy);
            func.blocks[twins[b].index()].insts.push(copy);
            for k in 0..func.results(i).len() {
                vmap.insert(func.results(i)[k], func.results(copy)[k]);
            }
        }
    }
    (twins, vmap)
}

/// Unroll every qualifying loop (innermost first, up to [`MAX_LOOPS`]). Returns whether the
/// function changed. Run [`crate::opt::optimize`]'s folding passes afterwards.
pub fn unroll(func: &mut Function) -> bool {
    unroll_cached(func, &mut None)
}

pub(crate) fn unroll_cached(func: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    let mut changed = false;
    for _ in 0..MAX_LOOPS {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        let Some(plan) = cfg
            .natural_loops()
            .iter()
            .find_map(|lp| analyze(func, cfg, lp))
        else {
            break;
        };
        apply(func, cfg, &plan);
        *cfg_slot = None;
        changed = true;
        crate::opt::remove_unreachable(func);
    }
    changed
}

fn def_inst(func: &Function, v: Value) -> Option<Inst> {
    match func.values[func.resolve(v).index()].def {
        ValueDef::Result(inst, 0) => Some(inst),
        _ => None,
    }
}

/// A loop found unrollable.
struct Plan {
    header: Block,
    /// The in-loop target of the header's test and the exit.
    body: Block,
    exit: Block,
    /// The blocks to clone, in reverse postorder (the header first).
    region: Vec<Block>,
    trips: u64,
}

fn analyze(func: &Function, cfg: &Cfg, lp: &Loop) -> Option<Plan> {
    let h = lp.header;
    let edges = crate::opt::induction::Edges::new(func, cfg, h)?;
    let (pre, pre_slot) = edges.enter;
    let (latch, latch_slot) = edges.back;
    // The test.
    let term = func.terminator(h)?;
    let InstData::Brif { cond, then, else_, .. } = func.inst(term) else {
        return None;
    };
    let (body, exit, cont_on_true) =
        match (lp.blocks.contains(&then.block), lp.blocks.contains(&else_.block)) {
            (true, false) => (then.block, else_.block, true),
            (false, true) => (else_.block, then.block, false),
            _ => return None,
        };
    if cfg.preds[exit.index()].len() != 1 || !cfg.dominates(h, exit) {
        return None;
    }
    let cmp = def_inst(func, *cond)?;
    let (cmp_data, args) = match func.inst(cmp) {
        d @ InstData::IntCmp { args, .. } | d @ InstData::FloatCmp { args, .. } => (d, *args),
        _ => return None,
    };
    let params = &func.blocks[h.index()].params;
    let is_param = |v: Value| params.iter().position(|&p| p == func.resolve(v));
    let (k, other) = match (is_param(args[0]), is_param(args[1])) {
        (Some(k), None) => (k, args[1]),
        (None, Some(k)) => (k, args[0]),
        _ => return None,
    };
    let limit = crate::opt::const_of(func, other)?;
    let p = params[k];
    // Start: the constant on the entering edge.
    let start = {
        let t = func.terminator(pre)?;
        crate::opt::const_of(func, func.inst(t).successors()[pre_slot].args[k])?
    };
    // Step: `p + c` / `p - c` on the back edge.
    let next = {
        let t = func.terminator(latch)?;
        func.inst(t).successors()[latch_slot].args[k]
    };
    let step_inst = def_inst(func, next)?;
    let step_data = func.inst(step_inst).clone();
    let InstData::Binary { op, args: sargs } = &step_data else {
        return None;
    };
    let step_const = match op {
        BinaryOp::Iadd | BinaryOp::Fadd => {
            if func.resolve(sargs[0]) == p {
                sargs[1]
            } else if func.resolve(sargs[1]) == p {
                sargs[0]
            } else {
                return None;
            }
        }
        BinaryOp::Isub | BinaryOp::Fsub if func.resolve(sargs[0]) == p => sargs[1],
        _ => return None,
    };
    let step_c = crate::opt::const_of(func, step_const)?;
    // Count the trips by running the test and the step on constants.
    let mut v = start;
    let mut trips = 0u64;
    loop {
        let c = eval::pure_inst(
            func,
            cmp_data,
            |a| {
                if func.resolve(a) == p {
                    v
                } else {
                    limit
                }
            },
        )?;
        if (c as u32 != 0) != cont_on_true {
            break;
        }
        trips += 1;
        if trips > MAX_TRIPS {
            return None;
        }
        v = eval::pure_inst(func, &step_data, |a| {
            if func.resolve(a) == p {
                v
            } else {
                step_c
            }
        })?;
    }
    if trips == 0 {
        return None;
    }
    // The region: blocks `h` dominates, minus the code after the exit.
    let region: Vec<Block> = cfg
        .rpo
        .iter()
        .copied()
        .filter(|&b| cfg.dominates(h, b) && !cfg.dominates(exit, b))
        .collect();
    let size: usize = region
        .iter()
        .map(|b| func.blocks[b.index()].insts.len())
        .sum();
    if size.saturating_mul(trips as usize + 1) > MAX_INSTS {
        return None;
    }
    // No other edge may re-enter the header (a second back edge from a side path).
    for &b in &region {
        if b == latch {
            continue;
        }
        if let Some(t) = func.terminator(b) {
            if func.inst(t).successors().iter().any(|c| c.block == h) {
                return None;
            }
        }
    }
    Some(Plan {
        header: h,
        body,
        exit,
        region,
        trips,
    })
}

fn apply(func: &mut Function, cfg: &Cfg, plan: &Plan) {
    let h = plan.header;
    let n = plan.trips as usize;
    // Clone the region n + 1 times; copy k's back edge enters copy k + 1 (the last copy's
    // back edge is dead once its test is resolved to the exit).
    let mut copies: Vec<(HashMap<Block, Block>, HashMap<Value, Value>)> = Vec::with_capacity(n + 1);
    for _ in 0..=n {
        let mut bmap = HashMap::new();
        let mut vmap = HashMap::new();
        for &b in &plan.region {
            let nb = func.create_block();
            bmap.insert(b, nb);
            let params = func.blocks[b.index()].params.clone();
            for p in params {
                let ty = func.value_type(p);
                let np = func.append_block_param(nb, ty);
                vmap.insert(p, np);
            }
        }
        copies.push((bmap, vmap));
    }
    for k in 0..=n {
        let next_h = if k < n { copies[k + 1].0[&h] } else { h };
        for &b in &plan.region {
            let nb = copies[k].0[&b];
            let insts = func.blocks[b.index()].insts.clone();
            for inst in insts {
                let mut data = func.inst(inst).clone();
                {
                    let (bmap, vmap) = &copies[k];
                    data.map_args(|v| *vmap.get(&v).unwrap_or(&v));
                    data.for_each_successor_mut(|c| {
                        c.block = if c.block == h {
                            next_h
                        } else {
                            *bmap.get(&c.block).unwrap_or(&c.block)
                        };
                    });
                }
                let ni = func.make_inst(data);
                func.copy_inst_meta(inst, ni);
                let olds = func.results(inst).to_vec();
                let news = func.results(ni).to_vec();
                for (o, nv) in olds.into_iter().zip(news) {
                    copies[k].1.insert(o, nv);
                }
                func.blocks[nb.index()].insts.push(ni);
            }
        }
        // Resolve the copy's test: into the body for the first n, to the exit for the last.
        let nh = copies[k].0[&h];
        let t = *func.blocks[nh.index()]
            .insts
            .last()
            .expect("header terminator");
        let target = if k == n {
            plan.exit
        } else if plan.body == h {
            next_h
        } else {
            copies[k].0[&plan.body]
        };
        let InstData::Brif { then, else_, .. } = func.inst(t).clone() else {
            unreachable!("the header ends in its test")
        };
        let dest = if then.block == target { then } else { else_ };
        func.insts[t.index()] = InstData::Jump { dest };
    }
    // The entering edge enters copy 0.
    let h0 = copies[0].0[&h];
    for &p in &cfg.preds[h.index()] {
        if cfg.dominates(h, p) {
            continue;
        }
        if let Some(t) = func.terminator(p) {
            func.insts[t.index()].for_each_successor_mut(|c| {
                if c.block == h {
                    c.block = h0;
                }
            });
        }
    }
    // Code after the exit read the header's values: now the last copy's.
    let last = &copies[n].1;
    let header_vals: HashMap<Value, Value> = {
        let mut m = HashMap::new();
        for &p in &func.blocks[h.index()].params {
            m.insert(p, last[&p]);
        }
        for &i in &func.blocks[h.index()].insts {
            for &r in func.results(i) {
                m.insert(r, last[&r]);
            }
        }
        m
    };
    let after: Vec<Block> = cfg
        .rpo
        .iter()
        .copied()
        .filter(|&b| cfg.dominates(plan.exit, b))
        .collect();
    for b in after {
        let insts = func.blocks[b.index()].insts.clone();
        for i in insts {
            func.insts[i.index()].map_args(|v| *header_vals.get(&v).unwrap_or(&v));
        }
    }
    // Layout: the copies where the loop was.
    let at = func
        .layout
        .iter()
        .position(|&b| b == h)
        .unwrap_or(func.layout.len());
    let mut new_blocks = Vec::new();
    for (bmap, _) in &copies {
        for b in &plan.region {
            new_blocks.push(bmap[b]);
        }
    }
    func.layout.splice(at..at, new_blocks);
}
