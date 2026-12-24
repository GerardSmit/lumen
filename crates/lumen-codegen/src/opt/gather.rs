//! One test for a run of tests in a loop that do not change there and leave to the same place or to
//! ones that rarely run. The loop then keeps one value alive instead of one for each of them. Where
//! they leave to different places, rarely run code finds the one that does.
use super::is_truth;
use crate::cfg::Cfg;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

/// Instructions between the tests of a run that are done before it, at most.
const MAX_BETWEEN: usize = 12;

/// Gather the runs of `f`; whether there were any.
pub(super) fn gather(f: &mut Function, cfg_slot: &mut Option<Cfg>) -> bool {
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(f));
    if cfg.natural_loops().is_empty() {
        *cfg_slot = Some(cfg);
        return false;
    }
    f.resolve_aliases();
    let mut home = vec![f.entry(); f.values.len()];
    for &b in &cfg.rpo {
        for &p in &f.blocks[b.index()].params {
            home[p.index()] = b;
        }
        for &i in &f.blocks[b.index()].insts {
            for r in f.results(i) {
                home[r.index()] = b;
            }
        }
    }
    let mut inner = vec![usize::MAX; f.blocks.len()];
    for (k, lp) in cfg.natural_loops().iter().enumerate() {
        for b in &lp.blocks {
            let x = &mut inner[b.index()];
            *x = k.min(*x);
        }
    }
    let mut inside = vec![usize::MAX; f.blocks.len()];
    let mut done = vec![false; f.blocks.len()];
    let mut known: FastMap<Vec<(Value, usize)>, Value> = FastMap::default();
    let mut changed = false;
    for (k, lp) in cfg.natural_loops().iter().enumerate() {
        for b in &lp.blocks {
            inside[b.index()] = k;
        }
        for &b in lp.blocks.iter().filter(|b| inner[b.index()] == k) {
            if done[b.index()] {
                continue;
            }
            let fixed = |v: Value| inside[home[v.index()].index()] != k;
            let Some(run) = [1, 0].into_iter().find_map(|slot| run(f, &cfg, b, slot, fixed)) else { continue };
            let tests: Vec<(Value, usize)> = run.steps.iter().filter(|s| s.fixed).map(|s| (s.cond, s.slot)).collect();
            for s in &run.steps {
                done[s.block.index()] = true;
            }
            let all = match known.get(&tests) {
                Some(&v) => v,
                None => {
                    let v = join(f, &cfg, &home, &tests);
                    known.insert(tests, v);
                    v
                }
            };
            run.replace(f, all);
            changed = true;
        }
    }
    if !changed {
        *cfg_slot = Some(cfg);
    }
    changed
}

/// A test at the end of `block`: its successor `slot` leaves, to `off`.
struct Step {
    block: Block,
    cond: Value,
    slot: usize,
    off: BlockCall,
    fixed: bool,
}

/// Tests in a row, and where they go on to when none leaves.
struct Run {
    steps: Vec<Step>,
    on: BlockCall,
}

/// The run that begins with the branch of `b`, whose successor `slot` leaves.
fn run(f: &Function, cfg: &Cfg, b: Block, slot: usize, fixed: impl Fn(Value) -> bool) -> Option<Run> {
    let rare = |c: &BlockCall| f.blocks[c.block.index()].cold;
    let branch = |b: Block| match f.inst(f.terminator(b)?) {
        InstData::Brif { cond, then, else_, .. } if then.block != else_.block => Some((*cond, [then, else_])),
        _ => None,
    };
    let (cond, to) = branch(b).filter(|(cond, _)| fixed(*cond))?;
    let (first, mut on) = (to[slot], to[1 - slot]);
    let mut steps = vec![Step { block: b, cond, slot, off: first.clone(), fixed: true }];
    let mut last = (1, on);
    let mut between = 0;
    let mut from = b;
    while on.args.is_empty() && cfg.preds[on.block.index()] == [from] {
        let block = on.block;
        let insts = &f.blocks[block.index()].insts;
        between += insts.len() - 1;
        if between > MAX_BETWEEN || !insts[..insts.len() - 1].iter().all(|&i| f.inst(i).is_pure()) {
            break;
        }
        let Some((cond, to)) = branch(block) else { break };
        let slot = match (to[0] == first, to[1] == first) {
            (true, false) => 0,
            (false, true) => 1,
            _ if rare(first) && !f.blocks[b.index()].cold && rare(to[0]) != rare(to[1]) => usize::from(rare(to[1])),
            _ => break,
        };
        let fixed = fixed(cond);
        if !fixed && !rare(to[slot]) {
            break;
        }
        steps.push(Step { block, cond, slot, off: to[slot].clone(), fixed });
        on = to[1 - slot];
        if fixed {
            last = (steps.len(), on);
        }
        from = block;
    }
    steps.truncate(last.0);
    (steps.len() > 1).then(|| Run { steps, on: last.1.clone() })
}

impl Run {
    /// Put the test for `all` in the place of those that do not change; the others follow it.
    fn replace(self, f: &mut Function, all: Value) {
        let b = self.steps[0].block;
        let mut between = InstList::new();
        for s in &self.steps[1..] {
            let insts = &mut f.blocks[s.block.index()].insts;
            let end = insts.len() - 1;
            between.extend_from_slice(&insts[..end]);
            insts.splice(..end, []);
        }
        let insts = &mut f.blocks[b.index()].insts;
        let end = insts.len() - 1;
        insts.splice(end..end, between);
        let to = |block| BlockCall { block, args: ValueList::new() };
        let test = |s: &Step, on: BlockCall| {
            let (then, else_) = if s.slot == 0 { (s.off.clone(), on) } else { (on, s.off.clone()) };
            InstData::Brif { cond: s.cond, then, else_, odds: Odds::default() }
        };
        let mut on = self.on;
        for s in self.steps.iter().rev().filter(|s| !s.fixed) {
            if let Some(t) = f.terminator(s.block) {
                f.insts[t.index()] = test(s, on);
            }
            on = to(s.block);
        }
        // (When all the others hold, it is the last one that does not.)
        let mut off = self.steps[self.steps.len() - 1].off.clone();
        for s in self.steps[..self.steps.len() - 1].iter().rev() {
            if s.off == off {
                continue;
            }
            let which = f.create_block();
            f.blocks[which.index()].cold = true;
            f.layout.push(which);
            let data = test(s, off);
            let i = f.make_inst(data);
            f.blocks[which.index()].insts.push(i);
            off = to(which);
        }
        if let Some(t) = f.terminator(b) {
            f.insts[t.index()] = InstData::Brif { cond: all, then: on, else_: off, odds: Odds::default() };
        }
    }
}

/// Whether none of `tests` leaves, computed where the last of their conditions is.
fn join(f: &mut Function, cfg: &Cfg, home: &[Block], tests: &[(Value, usize)]) -> Value {
    let at = |v: Value| home[v.index()];
    let last = tests.iter().map(|t| at(t.0)).reduce(|a, b| if cfg.dominates(a, b) { b } else { a }).unwrap_or(f.entry());
    let mut code = Vec::new();
    let mut put = |f: &mut Function, data: InstData| {
        let i = f.make_inst(data);
        code.push(i);
        f.results(i)[0]
    };
    let mut all = None;
    for &(v, slot) in tests {
        let stays = if slot == 1 && is_truth(f, v, 4) {
            v
        } else {
            let ty = f.value_type(v);
            let zero = put(f, InstData::Iconst { ty, imm: 0 });
            put(f, InstData::IntCmp { cc: if slot == 1 { IntCC::Ne } else { IntCC::Eq }, args: [v, zero] })
        };
        all = Some(match all {
            Some(a) => put(f, InstData::Binary { op: BinaryOp::Band, args: [a, stays] }),
            None => stays,
        });
    }
    let insts = &mut f.blocks[last.index()].insts;
    let end = insts.len() - 1;
    insts.splice(end..end, code);
    all.unwrap_or(tests[0].0)
}
