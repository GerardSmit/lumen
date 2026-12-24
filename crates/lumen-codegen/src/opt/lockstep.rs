//! Counters of one loop that go the same way by the same step stay as far apart as they start, and those that
//! go opposite ways keep their sum. One of them runs, and the others are computed from it: in rare code and
//! behind the loop, and in what they address, which starts that much further on instead.

use super::induction::{edge_arg, step, Edges};
use super::{const_of, remove_params};
use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use lumen_common::fasthash::FastMap;

struct Counter {
    /// Which parameter of the header it is.
    k: usize,
    value: Value,
    next: Value,
    step: i64,
    /// What the usual iterations use it for: the shifts that only scale it in an address, and other things.
    scaled: Vec<Inst>,
    other: bool,
}

/// An address that has the counter `of`, scaled, added to a value that the loop does not change.
struct Place {
    of: usize,
    sum: Inst,
    base: Value,
    shift: Value,
}

pub(super) fn one_counter(f: &mut Function, cfg: &Cfg) -> bool {
    let loops = cfg.natural_loops();
    if loops.is_empty() {
        return false;
    }
    f.resolve_aliases();
    let mut changed = false;
    for lp in loops {
        changed |= in_loop(f, cfg, lp);
    }
    changed
}

fn in_loop(f: &mut Function, cfg: &Cfg, lp: &Loop) -> bool {
    let h = lp.header;
    if f.blocks[h.index()].cold || f.blocks[h.index()].few_trips {
        return false;
    }
    let Some(edges) = Edges::new(f, cfg, h) else { return false };
    let mut all: Vec<Counter> = Vec::new();
    for (k, &value) in f.blocks[h.index()].params.iter().enumerate() {
        if f.value_type(value) != Type::I64 {
            continue;
        }
        let next = edge_arg(f, edges.back, k);
        let Some(by) = step(f, value, next).filter(|&by| by != 0) else { continue };
        all.push(Counter { k, value, next, step: by as i64, scaled: Vec::new(), other: false });
    }
    let paired = |c: &Counter| all.iter().any(|o| o.k != c.k && o.step.unsigned_abs() == c.step.unsigned_abs());
    if !all.iter().any(paired) {
        return false;
    }
    let places = look(f, lp, edges, &mut all);
    // The counters that stay, and for each other one which of them it is computed from.
    let mut stays: Vec<usize> = (0..all.len()).filter(|&c| all[c].other).collect();
    let mut follows: Vec<(usize, usize)> = Vec::new();
    let mut rest: Vec<usize> = (0..all.len()).filter(|&c| !all[c].other).collect();
    rest.sort_by_key(|&c| std::cmp::Reverse(all[c].scaled.len()));
    for c in rest {
        let same = stays.iter().copied().find(|&s| all[s].step == all[c].step);
        let opposite = || stays.iter().copied().find(|&s| all[c].scaled.is_empty() && all[s].step == all[c].step.wrapping_neg());
        match same.or_else(opposite) {
            Some(s) => follows.push((c, s)),
            None => stays.push(c),
        }
    }
    if follows.is_empty() {
        return false;
    }
    let mut drop = vec![false; f.blocks[h.index()].params.len()];
    let mut bases: FastMap<(Value, usize, Value), Value> = FastMap::default();
    let mut computed = Vec::new();
    for &(c, s) in &follows {
        let (own, lead) = (&all[c], &all[s]);
        let (from, to) = (edge_arg(f, edges.enter, lead.k), edge_arg(f, edges.enter, own.k));
        let same = own.step == lead.step;
        let apart = ahead(f, edges, if same { BinaryOp::Isub } else { BinaryOp::Iadd }, [to, from]);
        for p in places.iter().filter(|p| p.of == c) {
            let base = *bases.entry((p.base, c, p.shift)).or_insert_with(|| {
                let past = ahead(f, edges, BinaryOp::Ishl, [apart, p.shift]);
                ahead(f, edges, BinaryOp::Iadd, [p.base, past])
            });
            let scaled = f.make_inst(InstData::Binary { op: BinaryOp::Ishl, args: [lead.value, p.shift] });
            f.insts[p.sum.index()] = InstData::Binary { op: BinaryOp::Iadd, args: [base, f.results(scaled)[0]] };
            let b = lp.blocks.iter().find(|b| f.blocks[b.index()].insts.contains(&p.sum)).expect("a block of the loop");
            let insts = &mut f.blocks[b.index()].insts;
            let at = insts.iter().position(|&i| i == p.sum).expect("found there");
            insts.insert(at, scaled);
        }
        let data = if same {
            InstData::Binary { op: BinaryOp::Iadd, args: [lead.value, apart] }
        } else {
            InstData::Binary { op: BinaryOp::Isub, args: [apart, lead.value] }
        };
        let i = f.make_inst(data);
        computed.push(i);
        f.replace_uses(own.value, f.results(i)[0]);
        // Its step is one of what it is now.
        drop[own.k] = true;
    }
    f.blocks[h.index()].insts.splice(..0, computed);
    let ways: Vec<(Inst, u32)> = [edges.enter, edges.back].iter().map(|&(b, slot)| (f.terminator(b).expect("it branches"), slot as u32)).collect();
    remove_params(f, h, &drop, &ways);
    f.resolve_aliases();
    true
}

/// What `op` gives for `args`, computed in front of the loop.
fn ahead(f: &mut Function, edges: Edges, op: BinaryOp, args: [Value; 2]) -> Value {
    let zero = |f: &Function, v: Value| const_of(f, v) == Some(0);
    if zero(f, args[1]) {
        return args[0];
    }
    match op {
        BinaryOp::Iadd if zero(f, args[0]) => return args[1],
        BinaryOp::Ishl if zero(f, args[0]) => return args[0],
        _ => {}
    }
    let i = f.make_inst(InstData::Binary { op, args });
    let list = &mut f.blocks[edges.enter.0.index()].insts;
    list.insert(list.len() - 1, i);
    f.results(i)[0]
}

/// Find out what the usual iterations of `lp` use the counters for.
fn look(f: &Function, lp: &Loop, edges: Edges, all: &mut [Counter]) -> Vec<Place> {
    let mut made = vec![false; f.values.len()];
    let mut uses = vec![0u32; f.values.len()];
    for &b in &lp.blocks {
        f.blocks[b.index()].params.iter().for_each(|p| made[p.index()] = true);
        for &i in &f.blocks[b.index()].insts {
            f.results(i).iter().for_each(|r| made[r.index()] = true);
            f.inst(i).for_each_arg(|a| uses[a.index()] += 1);
        }
    }
    let back = f.terminator(edges.back.0);
    let mut number: FastMap<Value, usize> = FastMap::default();
    for (c, own) in all.iter().enumerate() {
        number.insert(own.value, c);
        number.insert(own.next, c);
    }
    // Scaled counters: the shift, by how much, the counter, and the uses left to find.
    let mut scaled: FastMap<Value, (Inst, Value, usize, u32)> = FastMap::default();
    let mut places: Vec<Place> = Vec::new();
    for &b in lp.blocks.iter().filter(|b| !f.blocks[b.index()].cold) {
        for &i in &f.blocks[b.index()].insts {
            if let InstData::Binary { op, args: [x, y] } = *f.inst(i) {
                let own = number.get(&x).copied();
                if own.is_some_and(|c| all[c].value == x && f.results(i)[0] == all[c].next) {
                    continue;
                }
                if let Some(c) = own.filter(|&c| op == BinaryOp::Ishl && all[c].value == x && const_of(f, y).is_some_and(|k| k <= 3)) {
                    scaled.insert(f.results(i)[0], (i, y, c, uses[f.results(i)[0].index()]));
                    continue;
                }
                if op == BinaryOp::Iadd {
                    let found = [(x, y), (y, x)].into_iter().find(|(base, by)| !made[base.index()] && scaled.contains_key(by));
                    if let Some((base, by)) = found {
                        let s = scaled.get_mut(&by).expect("found");
                        s.3 -= 1;
                        places.push(Place { of: s.2, sum: i, base, shift: s.1 });
                        continue;
                    }
                }
            }
            if Some(i) == back {
                // (What goes back to the header is what each of them is there.)
                for (slot, call) in f.inst(i).successors().iter().enumerate() {
                    for (k, a) in call.args.iter().enumerate() {
                        let Some(&c) = number.get(a) else { continue };
                        all[c].other |= slot == edges.back.1 && !(all[c].k == k && all[c].next == *a);
                    }
                }
                if let InstData::Brif { cond, .. } = f.inst(i) {
                    if let Some(&c) = number.get(cond) {
                        all[c].other = true;
                    }
                }
                continue;
            }
            let mut read = |a: Value| {
                if let Some(&c) = number.get(&a) {
                    all[c].other = true;
                }
            };
            let inside = |c: &BlockCall| lp.blocks.contains(&c.block) && !f.blocks[c.block.index()].cold;
            match f.inst(i) {
                // What leaves the loop is computed there.
                d @ (InstData::Jump { .. } | InstData::Brif { .. }) => {
                    if let InstData::Brif { cond, .. } = d {
                        read(*cond);
                    }
                    d.successors().iter().filter(|c| inside(c)).for_each(|c| c.args.iter().for_each(|&a| read(a)));
                }
                d => d.for_each_arg(read),
            }
        }
    }
    for (i, _, c, left) in scaled.into_values() {
        all[c].other |= left != 0;
        all[c].scaled.push(i);
    }
    places
}
