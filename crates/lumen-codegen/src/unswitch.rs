//! Loops without the tests that come out the same in every iteration.
//!
//! Such a test (of a length, of the kind of an array, of whether a check in front of the loop held)
//! costs little by itself, but a loop may have more of them than work. They are tested together on
//! the way into the loop, and a copy of the loop's usual blocks runs when all come out as they are
//! expected to: its branches on them are gone. Its rare blocks are those of the loop itself, which
//! then runs what is left. A test with two usual ways gives a copy for each. The tests that numbers
//! pass in every iteration when they do at both ends (see [`crate::sweep`]) are made in front of an
//! inner loop, too. The copy of a loop that already has a place for such tests on the way into it goes
//! without what they decide itself.

use crate::cfg::{rare_in_loop, Cfg, Loop};
use crate::ir::*;
use crate::opt::integers::{doors, test_door};
use crate::settle::way_past;
use crate::sweep::{self, Front, Sweep};
use crate::unroll::copy_blocks;
use crate::version::{repair, taken, Fast, Taken, Way};
use lumen_common::fasthash::FastMap;

/// Loops copied per function at most.
const MAX_LOOPS: usize = 6;
/// Instructions of the usual blocks of a loop that is copied, at most.
const MAX_INSTS: usize = 900;
/// Instructions of all copies in a function, at most.
const MAX_COPIED: usize = 2500;
/// A loop has a test to drop for every so many instructions, and for every so many when it runs many
/// iterations each time.
const INSTS_PER_TEST: usize = 24;
const INSTS_PER_TEST_MANY: usize = 72;
/// And this many.
const MIN_TESTS: usize = 2;

struct Plan {
    header: Block,
    /// All blocks of the loop, and the usual ones.
    blocks: Vec<Block>,
    usual: Vec<Block>,
    /// How the tests are expected to come out.
    expected: Way,
    /// One that has two usual ways.
    either: Option<Value>,
    /// Those of numbers that change by the same every time.
    sweep: Option<Sweep>,
    /// The values made in the loop.
    made: Vec<bool>,
}

/// Drop unchanging tests from the loops that have many. `fast` are the copies made for other
/// reasons: the loops they were made of rarely run.
pub(crate) fn unswitch(func: &mut Function, cfg_slot: &mut Option<Cfg>, fast: &[Fast]) -> bool {
    let mut settled: Vec<Block> = fast.iter().map(|c| c.slow).collect();
    let mut copied = 0;
    let mut changed = test_ahead(func, cfg_slot, fast);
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
        // The first copy changes what the loop's own code reads: the second is entered by what was found then.
        let mut first = FastMap::default();
        match plan.either {
            Some(v) => {
                for slot in [0, 1] {
                    let mut way = plan.expected.clone();
                    way.push((v, slot));
                    settled.push(copy_for(func, cfg_slot, &plan, &way, &mut first));
                }
            }
            None => settled.push(copy_for(func, cfg_slot, &plan, &plan.expected, &mut first)),
        }
        // What the branches chose between is known in the copies.
        crate::opt::simplify_params(func);
    }
    changed
}

/// Drop the tests from the innermost loops of `fast` that can be made on the way into them.
fn test_ahead(func: &mut Function, cfg_slot: &mut Option<Cfg>, fast: &[Fast]) -> bool {
    func.resolve_aliases();
    let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
    let loops = cfg.natural_loops();
    let inner = |l: &&Loop| !loops.iter().any(|o| o.header != l.header && l.blocks.contains(&o.header));
    let found = doors(func, cfg, fast).into_iter().filter_map(|door| {
        let lp = loops.iter().find(|l| l.header == door.header).filter(inner)?;
        let (tests, _) = tests_of(func, cfg, lp)?;
        tests.sweep.is_some().then_some((door, tests))
    });
    let found = found.collect::<Vec<_>>();
    for (door, plan) in &found {
        let sweep = plan.sweep.as_ref().expect("a loop with tests to make ahead");
        let enter = func.blocks[door.from.index()].insts.pop().expect("a block ends in a branch");
        let args = func.inst(enter).successors()[0].args.to_vec();
        let conditions = sweep.conditions(&mut Front::new(func, door.from, door.header, &args, &plan.made, &mut FastMap::default()));
        func.blocks[door.from.index()].insts.push(enter);
        test_door(func, door, &conditions, &door.past);
        for &b in &plan.usual {
            if let (Some(slot), Some(t)) = (sweep.way(b), func.terminator(b)) {
                func.insts[t.index()] = InstData::Jump { dest: func.inst(t).successors()[slot].clone() };
            }
        }
    }
    if !found.is_empty() {
        *cfg_slot = None;
        crate::opt::simplify_params(func);
    }
    !found.is_empty()
}

/// Give the innermost loops that count in an F64 what every iteration finds to be an integer a copy of
/// their usual blocks, entered where it is known what they start with: a place for the test that lets
/// the copy count in an I64 (see [`crate::opt::induction::follow_whole_counters`]). `fast` gets the copies.
pub(crate) fn open_doors(func: &mut Function, cfg_slot: &mut Option<Cfg>, fast: &mut Vec<Fast>) -> bool {
    // A copy that is entered from somewhere the loop it is of cannot be reached from has no way past it.
    let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
    let past = |c: &&Fast| {
        let mut outside = cfg.preds[c.header.index()].iter().copied().filter(|&p| cfg.is_reachable(p) && !cfg.dominates(c.header, p));
        outside.next().is_some_and(|from| cfg.is_reachable(c.fail) && way_past(func, cfg, from, c.fail).is_some())
    };
    let mut settled: Vec<Block> = fast.iter().filter(past).map(|c| c.header).chain(fast.iter().map(|c| c.slow)).collect();
    let mut copied = 0;
    let mut changed = false;
    for _ in 0..MAX_LOOPS {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        let loops = cfg.natural_loops();
        let found = loops.iter().find_map(|lp| {
            let h = lp.header;
            let data = &func.blocks[h.index()];
            if settled.contains(&h) || h == func.entry() || data.cold || data.few_trips || loops.iter().any(|l| l.header != h && lp.blocks.contains(&l.header)) {
                return None;
            }
            let (usual, size) = usual_blocks(func, lp, &rare_in_loop(func, cfg, lp))?;
            if copied + size > MAX_COPIED || !crate::opt::induction::lacks_door(func, cfg, lp) {
                return None;
            }
            copied += size;
            Some(Plan { header: h, blocks: lp.blocks.clone(), usual, expected: Way::new(), either: None, sweep: None, made: made_in(func, lp) })
        });
        let Some(plan) = found else { break };
        changed = true;
        settled.extend(&plan.blocks);
        let header = copy_for(func, cfg_slot, &plan, &Way::new(), &mut FastMap::default());
        settled.push(header);
        fast.push(Fast { header, fail: plan.header, slow: plan.header });
    }
    changed
}

/// The blocks of `lp` but the `rare` ones, and how many instructions they have, unless that is much.
fn usual_blocks(func: &Function, lp: &Loop, rare: &[bool]) -> Option<(Vec<Block>, usize)> {
    let usual: Vec<Block> = lp.blocks.iter().copied().filter(|b| !rare[b.index()]).collect();
    let size: usize = usual.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
    (size <= MAX_INSTS && usual.contains(&lp.header)).then_some((usual, size))
}

/// Which values the blocks of `lp` make.
fn made_in(func: &Function, lp: &Loop) -> Vec<bool> {
    let mut made = vec![false; func.values.len()];
    for b in &lp.blocks {
        let data = &func.blocks[b.index()];
        for &v in data.params.iter().chain(data.insts.iter().flat_map(|&i| func.results(i))) {
            made[v.index()] = true;
        }
    }
    made
}

/// What to copy of a loop, and how many instructions that makes.
fn plan(func: &Function, cfg: &Cfg, lp: &Loop) -> Option<(Plan, usize)> {
    let (plan, dropped) = tests_of(func, cfg, lp)?;
    let size: usize = plan.usual.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
    let per_test = if func.blocks[lp.header.index()].many_trips { INSTS_PER_TEST_MANY } else { INSTS_PER_TEST };
    if dropped < MIN_TESTS || dropped * per_test < size {
        return None;
    }
    let size = if plan.either.is_some() { 2 * size } else { size };
    Some((plan, size))
}

/// The tests of a loop that can be made in front of it, and how many branches they decide.
fn tests_of(func: &Function, cfg: &Cfg, lp: &Loop) -> Option<(Plan, usize)> {
    let h = lp.header;
    if func.blocks[h.index()].cold || func.blocks[h.index()].few_trips {
        return None;
    }
    let rare = rare_in_loop(func, cfg, lp);
    let mut inside = vec![false; func.blocks.len()];
    for b in &lp.blocks {
        inside[b.index()] = true;
    }
    let (usual, _) = usual_blocks(func, lp, &rare)?;
    let made = made_in(func, lp);
    let mut changes = made.clone();
    for &i in lp.blocks.iter().flat_map(|b| &func.blocks[b.index()].insts) {
        let (data, results) = (func.inst(i), func.results(i));
        if results.len() == 1 && data.is_pure() {
            let mut same = true;
            data.for_each_arg(|a| same &= !changes[func.resolve(a).index()]);
            changes[results[0].index()] = !same;
        }
    }
    // Each test, the way it is expected to go when there is one, and how many branches it decides.
    let mut tests: Vec<(Value, Option<usize>, usize)> = Vec::new();
    for &b in &usual {
        let InstData::Brif { cond, then, else_, .. } = func.inst(func.terminator(b)?) else { continue };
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
    let inner = !cfg.natural_loops().iter().any(|l| l.header != h && inside[l.header.index()]);
    let sweep = inner.then(|| sweep::find(func, cfg, lp, &usual, &rare, &changes)).flatten();
    let either = tests.iter().filter(|t| t.1.is_none()).max_by_key(|t| t.2).map(|t| (t.0, t.2));
    let expected: Way = tests.iter().filter_map(|t| Some((t.0, t.1?))).collect();
    let dropped = tests.iter().filter(|t| t.1.is_some()).map(|t| t.2).sum::<usize>() + either.map_or(0, |e| e.1)
        + sweep.as_ref().map_or(0, Sweep::len);
    Some((Plan { header: h, blocks: lp.blocks.clone(), usual, expected, either: either.map(|e| e.0), sweep, made }, dropped))
}

/// Enter the loop of `plan` through a test of `way`, and a copy without the branches it decides when
/// it holds. The header of the copy is returned. `first` is what the tests in front of the loop know of its
/// first iteration.
fn copy_for(func: &mut Function, cfg_slot: &mut Option<Cfg>, plan: &Plan, way: &Way, first: &mut FastMap<Value, Value>) -> Block {
    let h = plan.header;
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let n_old = func.values.len();
    let (twins, vmap) = copy_blocks(func, &plan.usual, None);
    let copy = twins[&h];
    for &b in &plan.usual {
        let twin = twins[&b];
        let (data, old) = (func.blocks[b.index()].clone(), &mut func.blocks[twin.index()]);
        (old.few_trips, old.many_trips, old.trips) = (data.few_trips, data.many_trips, data.trips);
        let t = func.terminator(twin).expect("a loop block ends in a branch");
        let cond = func.terminator(b).and_then(|t| match func.inst(t) {
            InstData::Brif { cond, .. } => Some(func.resolve(*cond)),
            _ => None,
        });
        let swept = plan.sweep.as_ref().and_then(|s| s.way(b));
        if let InstData::Brif { then, else_, .. } = func.inst(t) {
            if let Some(slot) = swept.or_else(|| way.iter().find(|w| Some(w.0) == cond).map(|w| w.1)) {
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
    let mut front = Front::new(func, door, h, &args, &plan.made, first);
    let mut way: Way = way.iter().map(|&(v, slot)| (front.first(v), slot)).collect();
    if let Some(sweep) = &plan.sweep {
        way.extend(sweep.conditions(&mut front).into_iter().map(|c| (c, 0)));
    }
    // Without a test of its own it is a place for one, in front of the copy alone.
    let inside = way.is_empty().then(|| func.create_block());
    let cond = if way.is_empty() {
        let yes = func.make_inst(InstData::Iconst { ty: Type::I32, imm: 1 });
        func.blocks[door.index()].insts.push(yes);
        func.results(yes)[0]
    } else {
        taken(func, door, &way, &mut Taken::default(), |v| v)
    };
    let mut to = BlockCall { block: copy, args: args.clone() };
    if let Some(inside) = inside {
        let on = func.make_inst(InstData::Jump { dest: std::mem::replace(&mut to, BlockCall { block: inside, args: ValueList::new() }) });
        func.blocks[inside.index()].insts.push(on);
    }
    let enter = func.make_inst(InstData::Brif { cond, then: to, else_: BlockCall { block: h, args }, odds: Odds::default() });
    func.blocks[door.index()].insts.push(enter);
    let at = func.layout.iter().position(|&b| b == h).unwrap_or(func.layout.len());
    func.layout.splice(at..at, std::iter::once(door).chain(inside).chain(plan.usual.iter().map(|b| twins[b])));
    let updated = Cfg::new(func);
    // (The ways not taken.)
    func.layout.retain(|&b| updated.is_reachable(b));
    repair(func, &updated, &plan.blocks, &vmap, n_old);
    *cfg_slot = Some(updated);
    copy
}
