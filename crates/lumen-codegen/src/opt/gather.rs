//! One test for a run of tests in a loop that do not change there and leave to the same place. The
//! loop then keeps one value alive instead of one for each of them.
use super::is_truth;
use crate::cfg::Cfg;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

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
            for x in &run.blocks {
                done[x.index()] = true;
            }
            let all = match known.get(&run.tests) {
                Some(&v) => v,
                None => {
                    let v = join(f, &cfg, &home, &run.tests);
                    known.insert(run.tests, v);
                    v
                }
            };
            if let Some(t) = f.terminator(b) {
                f.insts[t.index()] = InstData::Brif { cond: all, then: run.on, else_: run.off };
                changed = true;
            }
        }
    }
    if !changed {
        *cfg_slot = Some(cfg);
    }
    changed
}

/// Tests in a row: each condition with the successor slot that leaves, the blocks after the first
/// one, and where all of them go.
struct Run {
    tests: Vec<(Value, usize)>,
    blocks: Vec<Block>,
    on: BlockCall,
    off: BlockCall,
}

/// The run that begins with the branch of `b`, whose successor `slot` leaves.
fn run(f: &Function, cfg: &Cfg, b: Block, slot: usize, fixed: impl Fn(Value) -> bool) -> Option<Run> {
    let way = |b: Block, off: &BlockCall| {
        let InstData::Brif { cond, then, else_ } = f.inst(f.terminator(b)?) else { return None };
        if then.block == else_.block || !fixed(*cond) {
            return None;
        }
        match (then == off, else_ == off) {
            (false, true) => Some(((*cond, 1), then)),
            (true, false) => Some(((*cond, 0), else_)),
            _ => None,
        }
    };
    let InstData::Brif { then, else_, .. } = f.inst(f.terminator(b)?) else { return None };
    let off = [then, else_][slot];
    let (first, mut on) = way(b, off)?;
    let mut tests = vec![first];
    let mut blocks = Vec::new();
    let mut from = b;
    while on.args.is_empty() && cfg.preds[on.block.index()] == [from] && f.blocks[on.block.index()].insts.len() == 1 {
        let Some((test, next)) = way(on.block, off) else { break };
        if !tests.contains(&test) {
            tests.push(test);
        }
        from = on.block;
        blocks.push(from);
        on = next;
    }
    (!blocks.is_empty()).then(|| Run { tests, blocks, on: on.clone(), off: off.clone() })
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
