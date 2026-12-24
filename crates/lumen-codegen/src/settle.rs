//! Guards of a versioned loop's fast copy that hold on every iteration once they hold on the
//! first: they move to the dispatcher.
//!
//! A guard here is a branch every iteration runs. Either its condition does not change in the
//! loop, and the dispatcher checks it, or it depends on one block parameter that only ever holds
//! constants, for which the outcome is computed now. (The tag of a register that every iteration
//! leaves cleared, say, tested before the next write releases what it held.)
//!
//! When a check fails the dispatcher takes its way past the fast copy. A guard on what the loop
//! itself sets stays when what it holds on entry is not known: the original loop may well leave
//! there what fails it every time, and the fast copy would never run.

use crate::cfg::{Cfg, Loop};
use crate::eval;
use crate::ir::*;
use crate::licm::existing_preheader;
use crate::opt::const_of;
use crate::version::Fast;
use lumen_common::fasthash::FastMap;

/// Values a block parameter may have before it counts as unknown.
const MAX_VALUES: usize = 6;

/// Instructions of a condition the dispatcher repeats, at most.
const MAX_NODES: usize = 12;

/// Settle guards of the fast copies `copies`; whether the function changed.
pub(crate) fn settle_guards(func: &mut Function, cfg_slot: &mut Option<Cfg>, copies: &[Fast]) -> bool {
    let mut changed = false;
    for &copy in copies {
        let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
        let done = cfg
            .natural_loops()
            .iter()
            .find(|lp| lp.header == copy.header)
            .is_some_and(|lp| settle(func, &cfg, lp, copy));
        if done {
            changed = true;
        } else {
            *cfg_slot = Some(cfg);
        }
    }
    changed
}

/// The arguments the block nearest above `from` that branches to `fail` passes it, or none where
/// it takes none and all it reads is known at `from`.
pub(crate) fn way_past(func: &Function, cfg: &Cfg, from: Block, fail: Block) -> Option<Vec<Value>> {
    let above = cfg.idom.get(fail.index()).copied().flatten();
    if func.blocks[fail.index()].params.is_empty() && above.is_some_and(|d| cfg.dominates(d, from)) {
        return Some(Vec::new());
    }
    let mut b = from;
    loop {
        let &[p] = &cfg.preds[b.index()] else { return None };
        let t = func.terminator(p)?;
        if let Some(c) = func.inst(t).successors().iter().find(|c| c.block == fail) {
            return Some(c.args.to_vec());
        }
        b = p;
    }
}

/// What a loop's block parameters may hold: every value, or `None` when that is not known.
type Values = FastMap<Value, Option<Vec<Value>>>;

fn same(func: &Function, a: Value, b: Value) -> bool {
    a == b
        || func.value_type(a) == func.value_type(b)
            && const_of(func, a).is_some_and(|x| const_of(func, b) == Some(x))
}

fn values(func: &Function, lp: &Loop, defined: &[bool], entry: &[Value]) -> Values {
    let mut held: Values = FastMap::default();
    for &b in &lp.blocks {
        for (k, &p) in func.blocks[b.index()].params.iter().enumerate() {
            held.insert(p, Some(if b == lp.header { vec![func.resolve(entry[k])] } else { Vec::new() }));
        }
    }
    loop {
        let mut changed = false;
        for &b in &lp.blocks {
            let Some(t) = func.terminator(b) else { continue };
            for c in func.inst(t).successors().iter() {
                let params = &func.blocks[c.block.index()].params;
                for (&p, &a) in params.iter().zip(&c.args) {
                    let a = func.resolve(a);
                    if a == p || !matches!(held.get(&p), Some(Some(_))) {
                        continue;
                    }
                    let more = match held.get(&a) {
                        Some(v) => v.clone(),
                        None if !defined[a.index()] || const_of(func, a).is_some() => Some(vec![a]),
                        None => None,
                    };
                    let old = held.get_mut(&p).expect("a parameter of the loop");
                    match (more, old.as_mut()) {
                        (Some(more), Some(list)) => {
                            for v in more {
                                if !list.iter().any(|&x| same(func, x, v)) {
                                    list.push(v);
                                    changed = true;
                                }
                            }
                            if list.len() > MAX_VALUES {
                                *old = None;
                            }
                        }
                        _ => {
                            *old = None;
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            return held;
        }
    }
}

/// The instructions in the loop computing `v`, operands first, into `nodes`; its one parameter
/// operand into `leaf`. False when it reads memory, has more than one, or is long.
fn condition(func: &Function, defined: &[bool], held: &Values, v: Value, nodes: &mut Vec<Inst>, leaf: &mut Option<Value>) -> bool {
    let v = func.resolve(v);
    if !defined[v.index()] {
        return true;
    }
    if held.contains_key(&v) {
        return *leaf.get_or_insert(v) == v;
    }
    let ValueDef::Result(i, _) = func.values[v.index()].def else { return false };
    if nodes.contains(&i) {
        return true;
    }
    let data = func.inst(i);
    if !data.is_pure() || nodes.len() >= MAX_NODES {
        return false;
    }
    let mut ok = true;
    data.for_each_arg(|a| ok = ok && condition(func, defined, held, a, nodes, leaf));
    ok && nodes.len() < MAX_NODES && {
        nodes.push(i);
        true
    }
}

/// `cond` with `leaf` standing for `value`, when that and everything else it uses is constant.
fn outcome(func: &Function, nodes: &[Inst], cond: Value, leaf: Value, value: Value) -> Option<u64> {
    let mut known: FastMap<Value, u64> = FastMap::default();
    known.insert(leaf, const_of(func, value)?);
    let get = |known: &FastMap<Value, u64>, v: Value| {
        let v = func.resolve(v);
        known.get(&v).copied().or_else(|| const_of(func, v))
    };
    for &i in nodes {
        let data = func.inst(i);
        let mut all = true;
        data.for_each_arg(|a| all &= get(&known, a).is_some());
        let &[r] = func.results(i) else { return None };
        let c = match const_of(func, r) {
            Some(c) => c,
            None if all => eval::pure_inst(func, data, |v| get(&known, v).expect("checked above"))?,
            None => return None,
        };
        known.insert(r, c);
    }
    get(&known, cond)
}

struct Check {
    cond: Value,
    nodes: Vec<Inst>,
    /// The successor slot to require.
    slot: usize,
}

fn settle(func: &mut Function, cfg: &Cfg, lp: &Loop, copy: Fast) -> bool {
    let mut in_loop = vec![false; func.blocks.len()];
    for &b in &lp.blocks {
        in_loop[b.index()] = true;
    }
    let inside = |b: Block| in_loop[b.index()];
    let Some(ph) = existing_preheader(func, cfg, lp.header, inside) else { return false };
    if !cfg.is_reachable(copy.fail) || inside(copy.fail) {
        return false;
    }
    let Some(past) = way_past(func, cfg, ph, copy.fail) else { return false };
    let mut defined = vec![false; func.values.len()];
    for &b in &lp.blocks {
        for &p in &func.blocks[b.index()].params {
            defined[p.index()] = true;
        }
        for &i in &func.blocks[b.index()].insts {
            for &r in func.results(i) {
                defined[r.index()] = true;
            }
        }
    }
    let InstData::Jump { dest } = func.inst(func.terminator(ph).expect("a preheader ends in a jump")) else {
        return false;
    };
    let held = values(func, lp, &defined, &dest.args);

    let mut checks: Vec<Check> = Vec::new();
    let mut folds: Vec<(Block, usize)> = Vec::new();
    for &b in &lp.blocks {
        if !lp.latches.iter().all(|&l| cfg.dominates(b, l)) {
            continue;
        }
        let Some(&InstData::Brif { cond, ref then, ref else_, .. }) = func.terminator(b).map(|t| func.inst(t)) else {
            continue;
        };
        let stays = match (inside(then.block), inside(else_.block)) {
            (true, false) => Some(0),
            (false, true) => Some(1),
            _ => None,
        };
        let cond = func.resolve(cond);
        let (mut nodes, mut leaf) = (Vec::new(), None);
        if !condition(func, &defined, &held, cond, &mut nodes, &mut leaf) {
            continue;
        }
        let Some(leaf) = leaf else {
            if let Some(slot) = stays {
                checks.push(Check { cond, nodes, slot });
                folds.push((b, slot));
            }
            continue;
        };
        let Some(Some(list)) = held.get(&leaf) else { continue };
        let ways: Option<Vec<usize>> =
            list.iter().map(|&v| outcome(func, &nodes, cond, leaf, v).map(|c| usize::from(c == 0))).collect();
        let Some(&[slot, ref rest @ ..]) = ways.as_deref() else { continue };
        if stays.is_some_and(|s| s != slot) || rest.iter().any(|&w| w != slot) {
            continue;
        }
        folds.push((b, slot));
    }
    if folds.is_empty() {
        return false;
    }

    for (b, slot) in folds {
        let t = func.terminator(b).expect("a loop block ends in a branch");
        let kept = func.inst(t).successors()[slot].clone();
        func.insts[t.index()] = InstData::Jump { dest: kept };
    }
    let enter = func.blocks[ph.index()].insts.pop().expect("a preheader ends in a jump");
    let mut cur = ph;
    let mut all: Option<Value> = None;
    for c in checks {
        let ok = repeat(func, cur, &c);
        all = Some(match all {
            Some(a) => push(func, cur, InstData::Binary { op: BinaryOp::Band, args: [a, ok] }),
            None => ok,
        });
    }
    if let Some(cond) = all {
        let next = func.create_block();
        let br = func.make_inst(InstData::Brif {
            cond,
            then: BlockCall { block: next, args: ValueList::new() },
            else_: BlockCall { block: copy.fail, args: past.into() },
            odds: Odds::default(),
        });
        func.blocks[cur.index()].insts.push(br);
        let at = func.layout.iter().position(|&b| b == cur).map_or(func.layout.len(), |k| k + 1);
        func.layout.insert(at, next);
        cur = next;
    }
    func.blocks[cur.index()].insts.push(enter);
    true
}

fn push(func: &mut Function, b: Block, data: InstData) -> Value {
    let i = func.make_inst(data);
    func.blocks[b.index()].insts.push(i);
    func.results(i)[0]
}

/// Whether check `c` holds, computed at the end of `b`, as 0 or 1.
fn repeat(func: &mut Function, b: Block, c: &Check) -> Value {
    let mut map: FastMap<Value, Value> = FastMap::default();
    for &i in &c.nodes {
        let mut data = func.inst(i).clone();
        data.map_args(|a| {
            let a = func.resolve(a);
            map.get(&a).copied().unwrap_or(a)
        });
        let ni = func.make_inst(data);
        func.blocks[b.index()].insts.push(ni);
        let (old, new) = (func.results(i).to_vec(), func.results(ni).to_vec());
        map.extend(old.into_iter().zip(new));
    }
    let v = map.get(&c.cond).copied().unwrap_or(c.cond);
    let ty = func.value_type(v);
    let zero = push(func, b, InstData::Iconst { ty, imm: 0 });
    let cc = if c.slot == 0 { IntCC::Ne } else { IntCC::Eq };
    push(func, b, InstData::IntCmp { cc, args: [v, zero] })
}
