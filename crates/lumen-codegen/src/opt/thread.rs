//! Jump threading: a way into a block that decides the block's branch by the constants it passes
//! and the branches it took goes to a copy of the block without the branch. Short-circuit
//! conditions and values joined only to be tested leave such blocks.
use super::{const_data, const_of, is_truth};
use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;
use crate::version::repair;
use lumen_common::fasthash::FastMap;

/// Instructions a copied block may have, and all copies together.
const MAX_BLOCK: usize = 10;
const MAX_COPIED: usize = 400;
/// A copy can decide the block behind it, which the next round finds.
const ROUNDS: usize = 5;
/// Branches looked at above a way.
const ABOVE: usize = 8;

/// The values that are constants, and how comparisons came out.
#[derive(Clone, Default)]
struct Known {
    /// (Few: each is found by looking through them.)
    values: Vec<(Value, u64)>,
    tests: Vec<(IntCC, [Value; 2], bool)>,
}

impl Known {
    fn get(&self, f: &Function, v: Value) -> Option<u64> {
        let v = f.resolve(v);
        if let Some(c) = self.constant(v).or_else(|| const_of(f, v)) {
            return Some(c);
        }
        let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
        let InstData::IntCmp { cc, args } = *f.inst(i) else { return None };
        let args = args.map(|a| f.resolve(a));
        self.tests.iter().filter(|t| t.1 == args).find_map(|&(of, _, truth)| {
            if of == cc {
                Some(u64::from(truth))
            } else if of == cc.inverse() {
                Some(u64::from(!truth))
            } else {
                None
            }
        })
    }

    fn constant(&self, v: Value) -> Option<u64> {
        self.values.iter().find(|x| x.0 == v).map(|x| x.1)
    }

    fn add(&mut self, v: Value, c: u64) {
        if self.constant(v).is_none() {
            self.values.push((v, c));
        }
    }

    fn set(&mut self, v: Value, c: u64) {
        match self.values.iter_mut().find(|x| x.0 == v) {
            Some(x) => x.1 = c,
            None => self.values.push((v, c)),
        }
    }
}

/// Thread the jumps of `f`; whether it changed. `cfg` describes `f` before and after when some.
pub(super) fn thread(f: &mut Function, cfg: &mut Option<Cfg>) -> bool {
    let mut budget = MAX_COPIED;
    let mut changed = false;
    for _ in 0..ROUNDS {
        f.resolve_aliases();
        let graph = cfg.take().unwrap_or_else(|| Cfg::new(f));
        let ways = decided(f, &graph, &mut budget);
        if ways.is_empty() {
            *cfg = Some(graph);
            break;
        }
        *cfg = Some(redirect(f, ways));
        changed = true;
    }
    changed
}

/// Take out a test for one constant right before a test that the constant would fail as well.
/// Only the way that fails the second one, a cold one like that of the first, still needs it.
pub(super) fn drop_implied(f: &mut Function, cfg: &mut Option<Cfg>) -> bool {
    let graph = cfg.take().unwrap_or_else(|| Cfg::new(f));
    let mut changed = false;
    for &b in &graph.rpo {
        let Some(t) = f.terminator(b) else { continue };
        let InstData::Brif { cond, then, else_ } = f.inst(t).clone() else { continue };
        let ValueDef::Result(test, 0) = f.values[f.resolve(cond).index()].def else { continue };
        let InstData::IntCmp { cc, args: [x, k] } = *f.inst(test) else { continue };
        let Some(k) = const_of(f, k) else { continue };
        let (on, off) = match cc {
            IntCC::Ne => (&then, &else_),
            IntCC::Eq => (&else_, &then),
            _ => continue,
        };
        let next = on.block;
        if !f.blocks[off.block.index()].cold || f.blocks[next.index()].cold || graph.preds[next.index()] != [b] || !on.args.is_empty() || next == b {
            continue;
        }
        let Some((&last, body)) = f.blocks[next.index()].insts.split_last() else { continue };
        let InstData::Brif { cond: second, then: yes, else_: no } = f.inst(last) else { continue };
        if !body.iter().all(|&i| f.inst(i).is_pure() && f.results(i).len() == 1) {
            continue;
        }
        let mut known = Known::default();
        known.add(f.resolve(x), k);
        evaluate(f, body, &mut known);
        let Some(c) = known.get(f, *second) else { continue };
        let slot = usize::from(c == 0);
        let fails = [yes, no][slot].clone();
        if yes.block == no.block || !f.blocks[fails.block.index()].cold || fails.block == next {
            continue;
        }
        let (then, else_) = if cc == IntCC::Ne { (fails, off.clone()) } else { (off.clone(), fails) };
        let which = f.create_block();
        f.blocks[which.index()].cold = true;
        let br = f.make_inst(InstData::Brif { cond, then, else_ });
        f.blocks[which.index()].insts.push(br);
        f.layout.push(which);
        *f.insts[last.index()].successor_mut(slot) = BlockCall { block: which, args: ValueList::new() };
        f.insts[t.index()] = InstData::Jump { dest: BlockCall { block: next, args: ValueList::new() } };
        changed = true;
    }
    if !changed {
        *cfg = Some(graph);
    }
    changed
}

/// A block to copy: the successor slot some ways into it decide, and those ways (terminator,
/// successor slot and what is constant when it is taken).
struct Way {
    block: Block,
    slot: usize,
    edges: Vec<(Inst, usize, Known)>,
}

fn decided(f: &Function, cfg: &Cfg, budget: &mut usize) -> Vec<Way> {
    let mut ways = Vec::new();
    for &b in &cfg.rpo {
        let block = &f.blocks[b.index()];
        let preds = &cfg.preds[b.index()];
        if block.cold || block.insts.len() > MAX_BLOCK || preds.len() < 2 || b == f.entry() || cfg.heads_loop(b) {
            continue;
        }
        let Some((&t, body)) = block.insts.split_last() else { continue };
        let InstData::Brif { cond, then, else_ } = f.inst(t) else { continue };
        if cfg.heads_loop(then.block) || cfg.heads_loop(else_.block) || !body.iter().all(|&i| f.inst(i).is_pure() && f.results(i).len() == 1) {
            continue;
        }
        let (first, rest) = needed(f, body, *cond);
        let mut edges: [Vec<(Inst, usize, Known)>; 2] = [Vec::new(), Vec::new()];
        let mut all = 0;
        for &p in preds {
            let Some(pt) = f.terminator(p) else { continue };
            for (slot, call) in f.inst(pt).successors().iter().enumerate().filter(|(_, c)| c.block == b) {
                all += 1;
                if !matches!(f.inst(pt), InstData::Jump { .. } | InstData::Brif { .. }) {
                    continue;
                }
                let mut known = taken(f, cfg, p, b);
                pass(f, &block.params, &call.args, &mut known);
                evaluate(f, &first, &mut known);
                if let Some(c) = known.get(f, *cond) {
                    evaluate(f, &rest, &mut known);
                    edges[usize::from(c == 0)].push((pt, slot, known));
                }
            }
        }
        // One copy a round: where every way decides alike, folding the branch does.
        let slot = usize::from(edges[1].len() > edges[0].len());
        let edges = std::mem::take(&mut edges[slot]);
        if edges.is_empty() || edges.len() == all || *budget < block.insts.len() {
            continue;
        }
        *budget -= block.insts.len();
        ways.push(Way { block: b, slot, edges });
    }
    ways
}

/// What the branches taken on the only way to `p`, and from there to `b`, tell.
fn taken(f: &Function, cfg: &Cfg, p: Block, b: Block) -> Known {
    let mut known = Known::default();
    let (mut from, mut to) = (p, b);
    for _ in 0..ABOVE {
        if from == b {
            break;
        }
        if let Some(InstData::Brif { cond, then, else_ }) = f.terminator(from).map(|t| f.inst(t)) {
            if then.block != else_.block {
                holds(f, *cond, then.block == to, &mut known, 4);
            }
        }
        let [above] = cfg.preds[from.index()][..] else { break };
        (from, to) = (above, from);
    }
    known
}

/// Add what `cond` being nonzero or zero tells.
fn holds(f: &Function, cond: Value, truth: bool, known: &mut Known, depth: usize) {
    let cond = f.resolve(cond);
    if !truth {
        known.add(cond, 0);
    } else if is_truth(f, cond, 4) {
        known.add(cond, 1);
    }
    let ValueDef::Result(i, 0) = f.values[cond.index()].def else { return };
    match *f.inst(i) {
        InstData::Binary { op: BinaryOp::Band, args } if truth && depth > 0 && args.iter().all(|&a| is_truth(f, a, 4)) => {
            args.iter().for_each(|&a| holds(f, a, true, known, depth - 1));
        }
        InstData::Binary { op: BinaryOp::Bor, args } if !truth && depth > 0 => {
            args.iter().for_each(|&a| holds(f, a, false, known, depth - 1));
        }
        InstData::IntCmp { cc, args } => {
            let [a, b] = args.map(|v| f.resolve(v));
            known.tests.push((cc, [a, b], truth));
            if let (true, None, Some(c)) = (cc == if truth { IntCC::Eq } else { IntCC::Ne }, const_of(f, a), const_of(f, b)) {
                known.add(a, c);
            }
        }
        _ => {}
    }
}

/// The instructions of `body` that `cond` is made of, and the others.
fn needed(f: &Function, body: &[Inst], cond: Value) -> (Vec<Inst>, Vec<Inst>) {
    let mut wanted = vec![f.resolve(cond)];
    let (mut first, mut rest) = (Vec::with_capacity(body.len()), Vec::with_capacity(body.len()));
    for &i in body.iter().rev() {
        if wanted.contains(&f.results(i)[0]) {
            f.inst(i).for_each_arg(|a| wanted.push(f.resolve(a)));
            first.push(i);
        } else {
            rest.push(i);
        }
    }
    first.reverse();
    rest.reverse();
    (first, rest)
}

/// Add which of `params` are constants when they are `args`.
fn pass(f: &Function, params: &[Value], args: &[Value], known: &mut Known) {
    let passed: Vec<(Value, u64)> = params
        .iter()
        .zip(args)
        .filter_map(|(&p, &a)| Some((p, known.get(f, a)?)))
        .collect();
    for (p, c) in passed {
        known.set(p, c);
    }
}

/// Add the values of `body` that are constants.
fn evaluate(f: &Function, body: &[Inst], known: &mut Known) {
    if known.values.is_empty() && known.tests.is_empty() {
        return;
    }
    for &i in body {
        let of = |v: Value| known.get(f, v);
        let data = f.inst(i);
        let mut all = true;
        data.for_each_arg(|a| all &= of(a).is_some());
        let result = if all {
            eval::pure_inst(f, data, |v| of(v).unwrap_or_default())
        } else {
            match *data {
                InstData::Select { cond, if_true, if_false } => of(cond).and_then(|c| of(if c != 0 { if_true } else { if_false })),
                InstData::Binary { op: BinaryOp::Band, args } if args.iter().any(|&a| of(a) == Some(0)) => Some(0),
                InstData::Binary { op: BinaryOp::Bor, args: [a, b] }
                    if (of(a) == Some(1) && is_truth(f, b, 4)) || (of(b) == Some(1) && is_truth(f, a, 4)) =>
                {
                    Some(1)
                }
                _ => None,
            }
        };
        if let Some(c) = result {
            known.set(f.results(i)[0], c);
        }
    }
}

fn redirect(f: &mut Function, ways: Vec<Way>) -> Cfg {
    let n_old = f.values.len();
    let mut twins: FastMap<Value, Value> = FastMap::default();
    let mut region = Vec::with_capacity(ways.len());
    for Way { block: b, slot, edges } in ways {
        // Only what this block defines: other blocks are copied for ways of their own.
        let mut own: FastMap<Value, Value> = FastMap::default();
        let copy = f.create_block();
        f.blocks[copy.index()].cold = f.blocks[b.index()].cold;
        for p in f.blocks[b.index()].params.clone() {
            let ty = f.value_type(p);
            let twin = f.append_block_param(copy, ty);
            own.insert(p, twin);
        }
        // What every one of these ways agrees on is a constant in the copy.
        let insts = f.blocks[b.index()].insts.clone();
        let (&t, body) = insts.split_last().expect("a block ends in a branch");
        let mut agreed = Known::default();
        for (k, (_, _, one)) in edges.iter().enumerate() {
            if k == 0 {
                agreed.values.clone_from(&one.values);
            } else {
                agreed.values.retain(|&(v, c)| one.constant(v) == Some(c));
            }
        }
        for &i in body {
            let out = f.results(i)[0];
            let mut data = match agreed.constant(out) {
                Some(c) => const_data(f.value_type(out), c),
                None => f.inst(i).clone(),
            };
            data.map_args(|a| own.get(&a).copied().unwrap_or(a));
            let j = f.make_inst(data);
            f.copy_inst_meta(i, j);
            f.blocks[copy.index()].insts.push(j);
            let twin = f.results(j)[0];
            own.insert(out, twin);
        }
        let mut data = InstData::Jump { dest: f.inst(t).successors()[slot].clone() };
        data.map_args(|a| own.get(&a).copied().unwrap_or(a));
        let j = f.make_inst(data);
        f.blocks[copy.index()].insts.push(j);
        for (pt, at, _) in edges {
            f.insts[pt.index()].successor_mut(at).block = copy;
        }
        let at = f.layout.iter().position(|&x| x == b).unwrap_or(f.layout.len());
        f.layout.insert(at, copy);
        region.push(b);
        twins.extend(own);
    }
    let cfg = Cfg::new(f);
    repair(f, &cfg, &region, &twins, n_old);
    cfg
}
