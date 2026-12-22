//! Registers for parts of the lives of values the allocator spilled.
//!
//! A spilled value has its stack slot for as long as it lives. Where it is used often it gets a
//! register as well, in a *piece* of the code where one is free: the value is loaded on the ways into
//! the piece, and a value made there is stored on the ways out, which are rare exits as a rule, or
//! where it is made when that is cheaper. Values do not change once they are made, so that nothing
//! else keeps the two in step.
//!
//! The pieces are made of nodes: blocks, cut at the calls that overwrite registers. Rare blocks are
//! never part of one.

use super::*;
use lumen_common::fasthash::FastMap;

/// What the emitter does besides the instructions, each sorted by where. The moves of one place are
/// parallel.
#[derive(Default)]
pub struct Edits {
    /// Before the first instruction of a block.
    start: Vec<(u32, Move)>,
    /// Before and after an instruction.
    before: Vec<(u32, Move)>,
    after: Vec<(u32, Move)>,
    /// With the argument moves of a jump.
    jump: Vec<(u32, Move)>,
    /// On the way from one block to another, when neither has just that one.
    edge: Vec<(u64, Move)>,
    /// The registers of block parameters whose piece begins with them.
    params: FastMap<u32, PReg>,
}

fn at<K: Ord + Copy>(list: &[(K, Move)], key: K) -> &[(K, Move)] {
    let from = list.partition_point(|x| x.0 < key);
    let len = list[from..].partition_point(|x| x.0 == key);
    &list[from..from + len]
}

fn edge_key(from: usize, to: usize) -> u64 {
    (from as u64) << 32 | to as u64
}

impl Edits {
    pub fn start(&self, block: usize) -> &[(u32, Move)] {
        at(&self.start, block as u32)
    }
    pub fn before(&self, inst: usize) -> &[(u32, Move)] {
        at(&self.before, inst as u32)
    }
    pub fn after(&self, inst: usize) -> &[(u32, Move)] {
        at(&self.after, inst as u32)
    }
    pub fn jump(&self, inst: usize) -> &[(u32, Move)] {
        at(&self.jump, inst as u32)
    }
    pub fn edge(&self, from: usize, to: usize) -> &[(u64, Move)] {
        at(&self.edge, edge_key(from, to))
    }
    pub fn param(&self, v: VReg) -> Option<PReg> {
        self.params.get(&v.0).copied()
    }

    fn sort(&mut self) {
        self.start.sort_by_key(|x| x.0);
        self.before.sort_by_key(|x| x.0);
        self.after.sort_by_key(|x| x.0);
        self.jump.sort_by_key(|x| x.0);
        self.edge.sort_by_key(|x| x.0);
    }
}

/// Where a value is in a register: from one position to another.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub start: u32,
    pub end: u32,
    pub reg: PReg,
}

/// Rounds over what is left of a value.
const ROUNDS: usize = 2;
/// Registers looked at closely.
const CLOSER: usize = 2;
/// Nodes looked at for one function, over all values and registers.
const MAX_WORK: usize = 600_000;
/// What the references of a value have to weigh: some in a loop.
const LEAST: f64 = 16.0;

struct Node {
    block: u32,
    /// Positions.
    start: u32,
    end: u32,
    weight: f64,
    cold: bool,
    /// The call it starts after.
    call: Option<u32>,
    /// The first branch that leaves it before its end.
    leaves: Option<u32>,
}

#[derive(Clone, Copy)]
struct Ref {
    inst: u32,
    kind: OperandKind,
    late: bool,
}

/// A node where the value lives.
struct Live {
    node: u32,
    live_in: bool,
    /// The value is made here.
    made: bool,
    start: u32,
    end: u32,
    /// Positions of the first and last reference, if any.
    refs: Option<(u32, u32)>,
    /// What the references cost while the value is in memory.
    gain: f64,
}

/// A way from one node to another along which the value lives, by index in the list of [`Live`].
#[derive(Clone, Copy)]
struct Way {
    from: u32,
    to: u32,
    cost: f64,
}

#[derive(Clone, Copy, Default)]
struct Held {
    reg: Option<PReg>,
    /// The value is in the register at the start and at the end of the node.
    enters: bool,
    leaves: bool,
    /// It is stored on the ways out of the piece, not where it is made.
    stores: bool,
}

struct Plan {
    gain: f64,
    reg: PReg,
    nodes: Vec<(u32, bool, bool)>,
    stores: bool,
}

pub(super) struct Input<'a, I: MachInst> {
    pub code: &'a VCode<I>,
    pub info: &'a RegInfo,
    pub ops: &'a [Operand],
    pub op_start: &'a [u32],
    pub clobbers: &'a [Vec<u32>],
    pub locs: &'a [Loc],
    pub seg_offsets: &'a [u32],
    pub seg_items: &'a [(u32, u32)],
}

pub(super) struct Output {
    pub edits: Edits,
    /// The pieces of each value, `offsets[v]..offsets[v + 1]`, in order.
    pub offsets: Vec<u32>,
    pub pieces: Vec<Piece>,
}

/// What a block's references weigh: next to nothing in a rare one.
pub(super) fn weight(depth: u32, cold: bool) -> f64 {
    if cold { 8f64.powi(depth.min(3) as i32) / 1024.0 } else { 8f64.powi(depth.min(6) as i32) }
}

pub(super) fn split<I: MachInst>(input: &Input<'_, I>, assigned: &mut [Vec<(u32, u32, u32)>], used: &mut RegSet) -> Output {
    let Input { code, info, ops, op_start, clobbers, locs, seg_offsets, seg_items } = *input;
    let nv = locs.len();
    let mut out = Output { edits: Edits::default(), offsets: vec![0; nv + 1], pieces: Vec::new() };

    // ----- nodes -----
    let mut nodes: Vec<Node> = Vec::with_capacity(code.blocks.len());
    let mut first_node = Vec::with_capacity(code.blocks.len() + 1);
    let mut preds: Vec<(u32, u32)> = Vec::new();
    for (bi, b) in code.blocks.iter().enumerate() {
        first_node.push(nodes.len() as u32);
        let (mut start, mut call, mut leaves) = (use_pos(b.start), None, None);
        let weight = weight(b.loop_depth, b.cold);
        for i in b.start..b.end {
            let inst = &code.insts[i];
            if inst.leaves_early() {
                leaves = leaves.or(Some(i as u32));
            }
            if !b.cold && inst.is_call() && i + 1 < b.end {
                nodes.push(Node { block: bi as u32, start, end: use_pos(i), weight, cold: false, call, leaves: leaves.take() });
                (start, call) = (def_pos(i), Some(i as u32));
            }
        }
        nodes.push(Node { block: bi as u32, start, end: def_pos(b.end - 1), weight, cold: b.cold, call, leaves });
        preds.extend(b.succs.iter().map(|&s| (s as u32, bi as u32)));
    }
    first_node.push(nodes.len() as u32);
    let preds = Groups::new(code.blocks.len(), &preds);
    let node_at = |p: u32| nodes.partition_point(|n| n.start <= p) - 1;
    let last_node = |b: usize| first_node[b + 1] - 1;

    // Registers in use somewhere in a node, or overwritten there.
    let mut busy = vec![0u64; nodes.len()];
    for (r, list) in assigned.iter().enumerate() {
        for &(s, e, _) in list {
            let mut n = node_at(s);
            while n < nodes.len() && nodes[n].start <= e {
                busy[n] |= 1 << r;
                n += 1;
            }
        }
    }
    for (r, list) in clobbers.iter().enumerate() {
        for &p in list {
            busy[node_at(p)] |= 1 << r;
        }
    }

    // ----- references of the spilled values -----
    let spilled = |v: usize| matches!(locs[v], Loc::Stack(_));
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let mut all: Vec<Ref> = Vec::new();
    for i in 0..code.insts.len() {
        for o in &ops[op_start[i] as usize..op_start[i + 1] as usize] {
            if spilled(o.vreg.index()) {
                pairs.push((o.vreg.0, all.len() as u32));
                all.push(Ref { inst: i as u32, kind: o.kind, late: o.late });
            }
        }
    }
    let refs = Groups::new(nv, &pairs);
    drop(pairs);
    let mut param_of = vec![NONE; nv];
    for (bi, b) in code.blocks.iter().enumerate() {
        for &p in &b.params {
            param_of[p.index()] = bi as u32;
        }
    }

    // The most used per position first.
    let mut order: Vec<(f64, u32)> = Vec::new();
    for v in (0..nv).filter(|&v| spilled(v)) {
        let hot: f64 = refs.of(v).iter().map(|&k| &nodes[node_at(use_pos(all[k as usize].inst as usize))]).filter(|n| !n.cold).map(|n| n.weight).sum();
        let len: u32 = seg_items[seg_offsets[v] as usize..seg_offsets[v + 1] as usize].iter().map(|&(s, e)| e - s + 1).sum();
        if hot >= LEAST {
            order.push((hot / f64::from(len.max(1)), v as u32));
        }
    }
    order.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));

    let overlaps = |list: &[(u32, u32, u32)], s: u32, e: u32| {
        let i = list.partition_point(|x| x.1 < s);
        i < list.len() && list[i].0 <= e
    };
    let clobbered = |r: PReg, s: u32, e: u32| {
        let list = &clobbers[r.bit() as usize];
        let i = list.partition_point(|&p| p <= s);
        i < list.len() && list[i] <= e
    };

    let mut local = vec![NONE; nodes.len()];
    let mut found: Vec<(u32, Piece)> = Vec::new();
    let mut work = 0;
    for &(_, v) in &order {
        if work > MAX_WORK {
            break;
        }
        let vi = v as usize;
        let mine = refs.of(vi);
        // ----- where the value lives -----
        let made_by = match param_of[vi] {
            NONE => {
                let mut writes = mine.iter().map(|&k| all[k as usize]).filter(|r| r.kind != OperandKind::Use);
                let Some(first) = writes.next() else { continue };
                let last = writes.last().unwrap_or(first);
                if node_at(def_pos(first.inst as usize)) != node_at(def_pos(last.inst as usize)) {
                    continue;
                }
                Some((first, last))
            }
            _ if mine.iter().any(|&k| all[k as usize].kind != OperandKind::Use) => continue,
            _ => None,
        };
        let (home, class) = (locs[vi], code.class(VReg(v)));
        let made_at = made_by.map_or_else(|| use_pos(code.blocks[param_of[vi] as usize].start), |(f, _)| def_pos(f.inst as usize));
        let made_node = node_at(made_at) as u32;
        let mut live: Vec<Live> = Vec::new();
        let mut odd = false;
        for &(s, e) in &seg_items[seg_offsets[vi] as usize..seg_offsets[vi + 1] as usize] {
            let mut n = node_at(s);
            while n < nodes.len() && nodes[n].start <= e {
                let node = &nodes[n];
                let made = n as u32 == made_node;
                local[n] = live.len() as u32;
                live.push(Live {
                    node: n as u32,
                    live_in: s <= node.start && !made,
                    made,
                    start: s.max(node.start),
                    end: e.min(node.end),
                    refs: (made && param_of[vi] != NONE).then_some((made_at, made_at)),
                    gain: 0.0,
                });
                n += 1;
            }
        }
        for &k in mine {
            let r = all[k as usize];
            let i = r.inst as usize;
            let (first, last) = match r.kind {
                OperandKind::Use => (use_pos(i), if r.late { def_pos(i) } else { use_pos(i) }),
                OperandKind::Def => (def_pos(i), def_pos(i)),
                OperandKind::Mod => (use_pos(i), def_pos(i)),
            };
            let n = node_at(first);
            odd |= n != node_at(last) || local[n] == NONE;
            if odd {
                break;
            }
            let l = &mut live[local[n] as usize];
            let (a, b) = l.refs.get_or_insert((first, last));
            (*a, *b) = ((*a).min(first), (*b).max(last));
            l.gain += nodes[n].weight * if r.kind == OperandKind::Mod { 2.0 } else { 1.0 };
        }
        for l in &mut live {
            // What is loaded is there for a branch out of the middle too.
            if let (Some(j), Some((first, _)), true) = (nodes[l.node as usize].leaves, &mut l.refs, l.live_in) {
                *first = (*first).min(use_pos(j as usize));
            }
        }
        let mut ways: Vec<Way> = Vec::new();
        for (to, l) in live.iter().enumerate().filter(|(_, l)| l.live_in) {
            let node = &nodes[l.node as usize];
            let mut way = |m: u32| {
                let from = local[m as usize];
                odd |= from == NONE;
                ways.push(Way { from, to: to as u32, cost: node.weight.min(nodes[m as usize].weight) });
            };
            match node.call {
                Some(_) => way(l.node - 1),
                None => preds.of(node.block as usize).iter().for_each(|&b| way(last_node(b as usize))),
            }
        }
        let clear = |local: &mut Vec<u32>| live.iter().for_each(|l| local[l.node as usize] = NONE);
        if odd {
            clear(&mut local);
            continue;
        }

        // ----- pieces -----
        let used_in: Vec<u32> = (0..live.len() as u32)
            .filter(|&k| live[k as usize].refs.is_some() && !nodes[live[k as usize].node as usize].cold)
            .collect();
        let mut held = vec![Held::default(); live.len()];
        for _ in 0..ROUNDS {
            let mut plans: Vec<Plan> = Vec::new();
            // The registers with room at the most references.
            let mut best: Vec<(f64, usize, PReg)> = Vec::new();
            for (k, &r) in info.order[class_index(class)].iter().enumerate() {
                let bit = r.bit();
                let list = &assigned[bit as usize];
                let hope: f64 = used_in
                    .iter()
                    .map(|&k| (&live[k as usize], &held[k as usize]))
                    .filter(|(l, h)| {
                        let Some((a, b)) = l.refs else { return false };
                        h.reg.is_none() && (busy[l.node as usize] >> bit & 1 == 0 || !overlaps(list, a, b) && !clobbered(r, a, b))
                    })
                    .map(|(l, _)| l.gain)
                    .sum();
                if hope > 0.5 {
                    best.push((hope, k, r));
                }
            }
            work += used_in.len();
            best.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            best.truncate(CLOSER);
            for (_, _, r) in best {
                let bit = r.bit();
                let list = &assigned[bit as usize];
                let free = |s: u32, e: u32| !overlaps(list, s, e) && !clobbered(r, s, e);
                // Whether the register is free up to the last reference, from the first one, and between.
                let room: Vec<(bool, bool, bool)> = live
                    .iter()
                    .zip(&held)
                    .map(|(l, h)| {
                        if nodes[l.node as usize].cold || h.reg.is_some() {
                            return (false, false, false);
                        }
                        if busy[l.node as usize] >> bit & 1 == 0 {
                            return (true, true, true);
                        }
                        match l.refs {
                            Some((a, b)) => {
                                let mid = free(a, b);
                                (mid && free(l.start, b), mid && free(a, l.end), mid)
                            }
                            None => {
                                let all = free(l.start, l.end);
                                (all, all, false)
                            }
                        }
                    })
                    .collect();
                let mut group: Vec<u32> = (0..live.len() as u32).collect();
                fn root(group: &mut [u32], mut x: u32) -> u32 {
                    while group[x as usize] != x {
                        group[x as usize] = group[group[x as usize] as usize];
                        x = group[x as usize];
                    }
                    x
                }
                let inside = |w: &Way| {
                    let to = &live[w.to as usize];
                    room[w.from as usize].1
                        && room[w.to as usize].0
                        && nodes[to.node as usize].call.is_none_or(|c| clobbers[bit as usize].binary_search(&def_pos(c as usize)).is_err())
                };
                let within: Vec<bool> = ways.iter().map(inside).collect();
                for (w, _) in ways.iter().zip(&within).filter(|x| *x.1) {
                    let (a, b) = (root(&mut group, w.from), root(&mut group, w.to));
                    group[a as usize] = b;
                }
                // Nodes at the ends that only pass the value on are left out.
                let mut kept: Vec<bool> = room.iter().map(|r| r.0 || r.1 || r.2).collect();
                let (mut ins, mut outs) = (vec![0u32; live.len()], vec![0u32; live.len()]);
                for (w, _) in ways.iter().zip(&within).filter(|x| *x.1) {
                    ins[w.to as usize] += 1;
                    outs[w.from as usize] += 1;
                }
                loop {
                    let mut dropped = false;
                    for n in 0..live.len() {
                        dropped |= kept[n] && live[n].refs.is_none() && (ins[n] == 0 || outs[n] == 0);
                        if live[n].refs.is_none() && (ins[n] == 0 || outs[n] == 0) {
                            kept[n] = false;
                        }
                    }
                    if !dropped {
                        break;
                    }
                    (ins.fill(0), outs.fill(0));
                    for (w, _) in ways.iter().zip(&within).filter(|x| *x.1) {
                        if kept[w.from as usize] && kept[w.to as usize] {
                            ins[w.to as usize] += 1;
                            outs[w.from as usize] += 1;
                        }
                    }
                }
                let joined = |k: usize, w: &Way| within[k] && kept[w.from as usize] && kept[w.to as usize];
                let mut gain = vec![0f64; live.len()];
                let (mut exits, mut can_store) = (vec![0f64; live.len()], vec![true; live.len()]);
                let mut leaving = vec![false; live.len()];
                let mut maker = vec![NONE; live.len()];
                for n in (0..live.len()).filter(|&n| kept[n]) {
                    let g = root(&mut group, n as u32) as usize;
                    gain[g] += live[n].gain;
                    if live[n].made {
                        maker[g] = n as u32;
                    } else if ins[n] == 0 {
                        gain[g] -= nodes[live[n].node as usize].weight;
                    }
                }
                for (k, w) in ways.iter().enumerate().filter(|&(k, w)| !joined(k, w)) {
                    if kept[w.to as usize] && ins[w.to as usize] != 0 {
                        gain[root(&mut group, w.to) as usize] -= w.cost;
                    }
                    if kept[w.from as usize] {
                        let g = root(&mut group, w.from) as usize;
                        exits[g] += w.cost;
                        leaving[w.from as usize] = true;
                        can_store[g] &= room[w.from as usize].1;
                    }
                    let _ = k;
                }
                let mut of: Vec<Vec<(u32, bool, bool)>> = vec![Vec::new(); live.len()];
                let mut stores = vec![false; live.len()];
                for g in 0..live.len() {
                    if maker[g] != NONE && exits[g] > 0.0 {
                        let made = nodes[live[maker[g] as usize].node as usize].weight;
                        stores[g] = can_store[g] && exits[g] < made;
                        gain[g] -= if stores[g] { exits[g] } else { made };
                    }
                    if info.callee_saved.contains(r) && !used.contains(r) {
                        gain[g] -= 2.0;
                    }
                }
                for n in (0..live.len()).filter(|&n| kept[n]) {
                    let g = root(&mut group, n as u32) as usize;
                    if gain[g] > 0.5 {
                        of[g].push((n as u32, ins[n] != 0, outs[n] != 0 || stores[g] && leaving[n]));
                    }
                }
                plans.extend(of.into_iter().enumerate().filter(|(_, n)| !n.is_empty()).map(|(g, nodes)| Plan { gain: gain[g], reg: r, nodes, stores: stores[g] }));
            }
            plans.sort_by(|a, b| b.gain.total_cmp(&a.gain));
            let mut taken = false;
            for p in plans {
                if p.nodes.iter().any(|n| held[n.0 as usize].reg.is_some()) {
                    continue;
                }
                taken = true;
                if info.callee_saved.contains(p.reg) {
                    used.insert(p.reg);
                }
                let bit = p.reg.bit() as usize;
                for (n, enters, leaves) in p.nodes {
                    let l = &live[n as usize];
                    let (first, last) = l.refs.unwrap_or((l.start, l.end));
                    let (start, end) = (if enters { l.start } else { first }, if leaves { l.end } else { last });
                    let list = &mut assigned[bit];
                    let k = list.partition_point(|x| x.0 < start);
                    list.insert(k, (start, end, v));
                    busy[l.node as usize] |= 1 << bit;
                    found.push((v, Piece { start, end, reg: p.reg }));
                    held[n as usize] = Held { reg: Some(p.reg), enters, leaves, stores: p.stores };
                }
            }
            if !taken || live.iter().zip(&held).all(|(l, h)| h.reg.is_some() || l.gain < 1.0) {
                break;
            }
        }

        // ----- what moves -----
        let edits = &mut out.edits;
        let to = |src: Loc, dst: Loc| Move { src, dst, class };
        for (l, h) in live.iter().zip(&held) {
            let Some(r) = h.reg.map(Loc::Reg) else { continue };
            if l.made {
                if made_by.is_none() {
                    edits.params.insert(v, h.reg.expect("a piece has a register"));
                }
                // (No way out needs the slot when there is none.)
                if !h.stores && ways.iter().any(|w| needs_slot(w, &held)) {
                    match made_by {
                        Some((_, last)) => edits.after.push((last.inst, to(r, home))),
                        None => edits.start.push((param_of[vi], to(r, home))),
                    }
                }
            } else if !h.enters {
                let (first, _) = l.refs.expect("a piece starts at a reference");
                edits.before.push((first / 2, to(home, r)));
            }
        }
        for w in &ways {
            let (a, b) = (&held[w.from as usize], &held[w.to as usize]);
            let from = a.reg.filter(|_| a.leaves).map(Loc::Reg);
            let into = b.reg.filter(|_| b.enters).map(Loc::Reg);
            let mut moves = [None, None];
            if let Some(into) = into.filter(|&i| from != Some(i)) {
                moves[0] = Some(to(from.unwrap_or(home), into));
            }
            // (The ways inside a piece need no store.)
            if a.stores && from.is_some() && !(b.stores && into == from) {
                moves[1] = Some(to(from.expect("checked"), home));
            }
            let (m, n) = (&nodes[live[w.from as usize].node as usize], &nodes[live[w.to as usize].node as usize]);
            for mv in moves.into_iter().flatten() {
                if let Some(call) = n.call {
                    edits.before.push((call, mv));
                    continue;
                }
                let end = code.blocks[m.block as usize].end - 1;
                if code.insts[end].jump_args().is_some() && code.blocks[m.block as usize].succs.len() == 1 {
                    edits.jump.push((end as u32, mv));
                } else if preds.of(n.block as usize).len() == 1 {
                    edits.start.push((n.block, mv));
                } else {
                    edits.edge.push((edge_key(m.block as usize, n.block as usize), mv));
                }
            }
        }
        clear(&mut local);
    }

    out.edits.sort();
    out.edits.edge.dedup();
    found.sort_by_key(|(v, p)| (*v, p.start));
    for (v, _) in &found {
        out.offsets[*v as usize + 1] += 1;
    }
    for v in 0..nv {
        out.offsets[v + 1] += out.offsets[v];
    }
    out.pieces = found.into_iter().map(|x| x.1).collect();
    out
}

/// Whether the value is read from its slot after the way `w`.
fn needs_slot(w: &Way, held: &[Held]) -> bool {
    let (a, b) = (&held[w.from as usize], &held[w.to as usize]);
    !(a.leaves && b.enters && a.reg == b.reg && a.reg.is_some())
}
