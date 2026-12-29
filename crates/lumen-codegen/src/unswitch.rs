//! Loops without the tests that come out the same in every iteration.
//!
//! Such a test (of a length, of the kind of an array, of whether a check in front of the loop held)
//! costs little by itself, but a loop may have more of them than work. They are tested together on
//! the way into the loop, and a copy of the loop's usual blocks runs when all come out as they are
//! expected to: its branches on them are gone. Its rare blocks are those of the loop itself, which
//! then runs what is left. A test with two usual ways gives a copy for each. The tests that numbers
//! pass in every iteration when they do at both ends (see [`crate::sweep`]) are made in front of an
//! inner loop, too. When they do not at the far end, the copy runs up to the first iteration that one fails
//! in, where the loop itself goes on.

use crate::cfg::{rare_in_loop, Cfg, Loop};
use crate::ir::*;
use crate::settle::way_past;
use crate::sweep::{self, Front, Sweep};
use crate::unroll::copy_blocks;
use crate::version::{put, repair, taken, Fast, Taken, Way};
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
/// And this many, unless it is a fast copy, whose other tests are gone, or a short one that runs many iterations.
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
    let mut changed = false;
    for _ in 0..MAX_LOOPS {
        func.resolve_aliases();
        let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(func));
        // (Outer loops come first.)
        let found = cfg.natural_loops().iter().find_map(|lp| {
            if settled.contains(&lp.header) || lp.header == func.entry() {
                return None;
            }
            let least = if fast.iter().any(|c| c.header == lp.header) { 1 } else { MIN_TESTS };
            let found = plan(func, cfg, lp, least).filter(|(_, size)| copied + size <= MAX_COPIED);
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

/// What to copy of a loop with `least` tests to drop, and how many instructions that makes.
fn plan(func: &Function, cfg: &Cfg, lp: &Loop, least: usize) -> Option<(Plan, usize)> {
    let (plan, dropped) = tests_of(func, cfg, lp)?;
    let size: usize = plan.usual.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
    let many = func.blocks[lp.header.index()].many_trips;
    let per_test = if many { INSTS_PER_TEST_MANY } else { INSTS_PER_TEST };
    let least = if many && size <= INSTS_PER_TEST { 1 } else { least };
    if dropped < least || dropped * per_test < size {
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
    let same: Way = way.iter().map(|&(v, slot)| (front.first(v), slot)).collect();
    let mut way = same.clone();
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
    let mut other = BlockCall { block: h, args };
    let (mut enter, mut behind) = (None, None);
    if let Some(sweep) = plan.sweep.as_ref().filter(|s| s.restarts) {
        let part = stop_early(func, sweep, plan, door, (&mut to, &mut other), &same, first, (&twins, &vmap));
        (enter, behind) = (Some(part.0), Some(part.1));
    }
    let test = func.make_inst(InstData::Brif { cond, then: to, else_: other, odds: Odds::default() });
    func.blocks[door.index()].insts.push(test);
    let at = func.layout.iter().position(|&b| b == h).unwrap_or(func.layout.len());
    func.layout.splice(at..at, std::iter::once(door).chain(inside).chain(enter).chain(plan.usual.iter().map(|b| twins[b])).chain(behind.into_iter().flatten()));
    let updated = Cfg::new(func);
    // (The ways not taken.)
    func.layout.retain(|&b| updated.is_reachable(b));
    repair(func, &updated, &plan.blocks, &vmap, n_old);
    *cfg_slot = Some(updated);
    copy
}

/// Let the copy `to` of the loop of `plan` also run when the tests at `door`, in front of it, fail for some
/// iteration: up to that one, where the loop itself takes over. `other` is where those lead then, `way`
/// what they test apart from `sweep`. The block in front of the copy is returned, and those apart.
#[allow(clippy::too_many_arguments)]
fn stop_early(
    func: &mut Function,
    sweep: &Sweep,
    plan: &Plan,
    door: Block,
    (to, other): (&mut BlockCall, &mut BlockCall),
    way: &[(Value, usize)],
    first: &FastMap<Value, Value>,
    (twins, vmap): (&FastMap<Block, Block>, &FastMap<Value, Value>),
) -> (Block, [Block; 2]) {
    let (c, h) = (&sweep.clock, plan.header);
    let (short, enter, behind) = (func.create_block(), func.create_block(), func.create_block());
    let args = other.args.clone();
    let params = func.blocks[h.index()].params.clone();
    // What only counts along is not needed in the copy: where that stops is known.
    let steady: Vec<(usize, i64)> = sweep.steady.iter().copied().filter(|&(k, _)| params[k] != c.x).collect();
    let stop = func.append_block_param(enter, Type::I64);
    let then: Vec<Value> = steady.iter().map(|_| func.append_block_param(enter, Type::I64)).collect();
    let on = func.make_inst(InstData::Jump { dest: to.clone() });
    func.blocks[enter.index()].insts.push(on);

    let limit = Front::new(func, door, h, &args, &plan.made, &mut first.clone()).first(c.limit);
    let zero = put(func, door, InstData::Iconst { ty: Type::I64, imm: 0 });
    *to = BlockCall { block: enter, args: std::iter::once(limit).chain(steady.iter().map(|_| zero)).collect() };

    let part = sweep.part(&mut Front::new(func, short, h, &args, &plan.made, &mut first.clone()));
    let mut sums: ValueList = std::iter::once(part.stop).collect();
    for &(k, by) in &steady {
        let by = put(func, short, InstData::Iconst { ty: Type::I64, imm: by });
        let far = put(func, short, InstData::Binary { op: BinaryOp::Imul, args: [part.turns, by] });
        sums.push(put(func, short, InstData::Binary { op: BinaryOp::Iadd, args: [args[k], far] }));
    }
    let way: Way = way.iter().copied().chain(part.conditions.into_iter().map(|c| (c, 0))).collect();
    let cond = taken(func, short, &way, &mut Taken::default(), |v| v);
    let go = func.make_inst(InstData::Brif { cond, then: BlockCall { block: enter, args: sums }, else_: BlockCall { block: h, args: args.clone() }, odds: Odds::default() });
    func.blocks[short.index()].insts.push(go);
    *other = BlockCall { block: short, args: ValueList::new() };

    let last = twins[&c.b];
    let t = func.blocks[last.index()].insts.pop().expect("a loop block ends in a branch");
    let InstData::Brif { then: a, else_: b, odds, .. } = func.inst(t).clone() else { unreachable!("the test that ends a loop") };
    let ((body, out), odds) = if c.slot == 0 { ((a, b), odds) } else { ((b, a), odds.flipped()) };
    let x = vmap.get(&c.x).copied().unwrap_or(c.x);
    let goes_on = put(func, last, InstData::IntCmp { cc: c.cc, args: [x, stop] });
    let turn = func.make_inst(InstData::Brif { cond: goes_on, then: body, else_: BlockCall { block: behind, args: ValueList::new() }, odds });
    func.blocks[last.index()].insts.push(turn);
    let mut now: ValueList = func.blocks[twins[&h].index()].params.clone().into_iter().collect();
    for (&(k, _), &v) in steady.iter().zip(&then) {
        now[k] = v;
    }
    let early = put(func, behind, InstData::IntCmp { cc: c.cc, args: [x, limit] });
    let leave = func.make_inst(InstData::Brif { cond: early, then: BlockCall { block: h, args: now }, else_: out, odds: Odds::default() });
    func.blocks[behind.index()].insts.push(leave);
    (enter, [behind, short])
}
