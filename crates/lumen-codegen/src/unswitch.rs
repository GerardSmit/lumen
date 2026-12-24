//! Loops without the tests that come out the same in every iteration.
//!
//! Such a test (of a length, of the kind of an array, of whether a check in front of the loop held)
//! costs little by itself, but a loop may have more of them than work. They are tested together on
//! the way into the loop, and a copy of the loop's usual blocks runs when all come out as they are
//! expected to: its branches on them are gone. Its rare blocks are those of the loop itself, which
//! then runs what is left. A test with two usual ways gives a copy for each.

use crate::cfg::{rare_in_loop, Cfg, Loop};
use crate::ir::*;
use crate::unroll::copy_blocks;
use crate::version::{repair, taken, Fast, Taken, Way};

/// Loops copied per function at most.
const MAX_LOOPS: usize = 6;
/// Instructions of the usual blocks of a loop that is copied, at most.
const MAX_INSTS: usize = 900;
/// Instructions of all copies in a function, at most.
const MAX_COPIED: usize = 2500;
/// A loop has a test to drop for every so many instructions.
const INSTS_PER_TEST: usize = 24;
/// And this many.
const MIN_TESTS: usize = 3;

struct Plan {
    header: Block,
    /// All blocks of the loop, and the usual ones.
    blocks: Vec<Block>,
    usual: Vec<Block>,
    /// How the tests are expected to come out.
    expected: Way,
    /// One that has two usual ways.
    either: Option<Value>,
}

/// Drop unchanging tests from the loops that have many. `fast` are the copies made for other
/// reasons: the loops they were made of rarely run.
pub(crate) fn unswitch(func: &mut Function, cfg_slot: &mut Option<Cfg>, fast: &[Fast]) -> bool {
    let mut settled: Vec<Block> = fast.iter().map(|c| c.slow).collect();
    let mut copied = 0;
    let mut changed = false;
    for _ in 0..MAX_LOOPS {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        // (Outer loops come first.)
        let found = cfg.natural_loops().iter().find_map(|lp| {
            if settled.contains(&lp.header) || lp.header == func.entry() {
                return None;
            }
            let found = plan(func, cfg, lp).filter(|(_, size)| copied + size <= MAX_COPIED);
            if found.is_none() {
                settled.push(lp.header);
            }
            found
        });
        let Some((plan, size)) = found else { break };
        copied += size;
        changed = true;
        settled.extend(&plan.blocks);
        match plan.either {
            Some(v) => {
                for slot in [0, 1] {
                    let mut way = plan.expected.clone();
                    way.push((v, slot));
                    settled.push(copy_for(func, cfg_slot, &plan, &way));
                }
            }
            None => settled.push(copy_for(func, cfg_slot, &plan, &plan.expected)),
        }
        // What the branches chose between is known in the copies.
        crate::opt::simplify_params(func);
    }
    changed
}

/// What to copy of a loop, and how many instructions that makes.
fn plan(func: &Function, cfg: &Cfg, lp: &Loop) -> Option<(Plan, usize)> {
    let h = lp.header;
    if func.blocks[h.index()].cold || func.blocks[h.index()].few_trips {
        return None;
    }
    let rare = rare_in_loop(func, cfg, lp);
    let mut inside = vec![false; func.blocks.len()];
    for b in &lp.blocks {
        inside[b.index()] = true;
    }
    let usual: Vec<Block> = lp.blocks.iter().copied().filter(|b| !rare[b.index()]).collect();
    let size: usize = usual.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
    if size > MAX_INSTS || !usual.contains(&h) {
        return None;
    }
    let mut changes = vec![false; func.values.len()];
    for b in &lp.blocks {
        let data = &func.blocks[b.index()];
        for &v in data.params.iter().chain(data.insts.iter().flat_map(|&i| func.results(i))) {
            changes[v.index()] = true;
        }
    }
    // Each test, the way it is expected to go when there is one, and how many branches it decides.
    let mut tests: Vec<(Value, Option<usize>, usize)> = Vec::new();
    for &b in &usual {
        let InstData::Brif { cond, then, else_ } = func.inst(func.terminator(b)?) else { continue };
        let cond = func.resolve(*cond);
        if changes[cond.index()] || then.block == else_.block {
            continue;
        }
        let ways = [then.block, else_.block];
        let slot = match ways.map(|s| inside[s.index()] && !rare[s.index()]) {
            [true, false] => Some(0),
            [false, true] => Some(1),
            [false, false] => continue,
            // One of them only skips the other.
            [true, true] => match ways.map(|s| cfg.preds[s.index()].len() == 1 && func.blocks[s.index()].insts.len() > 1) {
                [true, false] => Some(0),
                [false, true] => Some(1),
                [false, false] => continue,
                [true, true] => None,
            },
        };
        match tests.iter_mut().find(|t| t.0 == cond) {
            Some(t) => {
                t.1 = t.1.filter(|_| t.1 == slot);
                t.2 += 1;
            }
            None => tests.push((cond, slot, 1)),
        }
    }
    let either = tests.iter().filter(|t| t.1.is_none()).max_by_key(|t| t.2).map(|t| (t.0, t.2));
    let expected: Way = tests.iter().filter_map(|t| Some((t.0, t.1?))).collect();
    let dropped = tests.iter().filter(|t| t.1.is_some()).map(|t| t.2).sum::<usize>() + either.map_or(0, |e| e.1);
    if dropped < MIN_TESTS || dropped * INSTS_PER_TEST < size {
        return None;
    }
    let size = if either.is_some() { 2 * size } else { size };
    Some((Plan { header: h, blocks: lp.blocks.clone(), usual, expected, either: either.map(|e| e.0) }, size))
}

/// Enter the loop of `plan` through a test of `way`, and a copy without the branches it decides when
/// it holds. The header of the copy is returned.
fn copy_for(func: &mut Function, cfg_slot: &mut Option<Cfg>, plan: &Plan, way: &Way) -> Block {
    let h = plan.header;
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let n_old = func.values.len();
    let (twins, vmap) = copy_blocks(func, &plan.usual, None);
    let copy = twins[&h];
    for &b in &plan.usual {
        let twin = twins[&b];
        let (data, old) = (func.blocks[b.index()].clone(), &mut func.blocks[twin.index()]);
        (old.share, old.few_trips, old.trips) = (data.share, data.few_trips, data.trips);
        let t = func.terminator(twin).expect("a loop block ends in a branch");
        if let InstData::Brif { cond, then, else_ } = func.inst(t) {
            let cond = func.resolve(*cond);
            if let Some(&(_, slot)) = way.iter().find(|w| w.0 == cond) {
                let dest = if slot == 0 { then.clone() } else { else_.clone() };
                func.insts[t.index()] = InstData::Jump { dest };
            }
        }
    }
    let door = func.create_block();
    for &p in cfg.preds[h.index()].iter().filter(|p| !plan.blocks.contains(p)) {
        let Some(t) = func.terminator(p) else { continue };
        func.insts[t.index()].for_each_successor_mut(|c| {
            if c.block == h {
                c.block = door;
            }
        });
    }
    let args: ValueList = func.blocks[h.index()].params.clone().into_iter().map(|p| {
        let ty = func.value_type(p);
        func.append_block_param(door, ty)
    }).collect();
    let cond = taken(func, door, way, &mut Taken::default(), |v| v);
    let enter = func.make_inst(InstData::Brif {
        cond,
        then: BlockCall { block: copy, args: args.clone() },
        else_: BlockCall { block: h, args },
    });
    func.blocks[door.index()].insts.push(enter);
    let at = func.layout.iter().position(|&b| b == h).unwrap_or(func.layout.len());
    func.layout.splice(at..at, std::iter::once(door).chain(plan.usual.iter().map(|b| twins[b])));
    let updated = Cfg::new(func);
    // (The ways not taken.)
    func.layout.retain(|&b| updated.is_reachable(b));
    repair(func, &updated, &plan.blocks, &vmap, n_old);
    *cfg_slot = Some(updated);
    copy
}
