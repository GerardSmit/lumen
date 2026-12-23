//! Registers for parts of the lives of values the allocator spilled.
//!
//! A spilled value has its stack slot for as long as it lives. Where it is used often it gets a
//! register as well, in a *piece* of the code where one is free: the value is loaded on the ways into
//! the piece, and a value made there is stored on the ways out, which are rare exits as a rule, or
//! where it is made when that is cheaper. Values do not change once they are made, so that nothing
//! else keeps the two in step.
//!
//! The pieces are made of nodes: blocks, cut at the calls that overwrite registers. Rare blocks are
//! never part of one: a value is in memory in all of them alike.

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

/// A node where the value lives; the first of the list stands for all rare ones.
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

/// The rare nodes in the list of [`Live`].
const RARE: u32 = 0;

/// A way from one node to another along which the value lives, by index in the list of [`Live`]. One
/// from a rare node to another is not listed.
#[derive(Clone, Copy)]
struct Way {
    from: u32,
    to: u32,
    cost: f64,
    nodes: (u32, u32),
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

/// A group of nodes the value could have the register `reg` in.
struct Plan {
    gain: f64,
    reg: PReg,
    /// In [`Room::picked`].
    nodes: std::ops::Range<usize>,
    stores: bool,
}

/// A node of a value while one register is looked at.
#[derive(Clone, Copy, Default)]
struct Spot {
    /// The register is free up to the last reference, and from the first one.
    until: bool,
    from: bool,
    /// It is, or between them.
    kept: bool,
    /// Ways of the group it is part of, in and out.
    ins: u32,
    outs: u32,
    /// The value goes from here to where it is not in the register.
    leaving: bool,
}

/// A group of nodes, by the node that stands for it.
#[derive(Clone, Copy)]
struct Group {
    gain: f64,
    exits: f64,
    can_store: bool,
    stores: bool,
    maker: u32,
}

/// The tables for one register, kept for the next.
#[derive(Default)]
struct Room {
    spots: Vec<Spot>,
    /// The parents of a union-find over the nodes.
    up: Vec<u32>,
    within: Vec<bool>,
    groups: Vec<Group>,
    /// The nodes of plans: the group and node, and whether the value is there at the start and the end.
    picked: Vec<(u32, u32, bool, bool)>,
    /// Nodes to leave out.
    out: Vec<u32>,
}

impl Room {
    /// Leave the nodes at the ends of the groups out that only pass the value on.
    fn trim(&mut self, live: &[Live], ways: &[Way], ends: &Ends) {
        let Room { spots, within, out, .. } = self;
        let idle = |s: &Spot, n: usize| s.kept && live[n].refs.is_none() && (s.ins == 0 || s.outs == 0);
        out.clear();
        out.extend(spots.iter().enumerate().filter(|(n, s)| idle(s, *n)).map(|(n, _)| n as u32));
        while let Some(n) = out.pop() {
            if !std::mem::take(&mut spots[n as usize].kept) {
                continue;
            }
            for k in ends.of(n).filter(|&k| within[k as usize]) {
                let w = &ways[k as usize];
                let (m, into) = if w.from == n { (w.to, true) } else { (w.from, false) };
                let s = &mut spots[m as usize];
                if s.kept {
                    *(if into { &mut s.ins } else { &mut s.outs }) -= 1;
                    if idle(s, m as usize) {
                        out.push(m);
                    }
                }
            }
        }
    }
}

/// The ways each node is an end of.
#[derive(Default)]
struct Ends {
    offsets: Vec<u32>,
    ways: Vec<u32>,
}

impl Ends {
    fn collect(&mut self, nodes: usize, ways: &[Way]) {
        self.offsets.clear();
        self.offsets.resize(nodes + 2, 0);
        for w in ways {
            self.offsets[w.from as usize + 2] += 1;
            self.offsets[w.to as usize + 2] += 1;
        }
        for n in 2..self.offsets.len() {
            self.offsets[n] += self.offsets[n - 1];
        }
        self.ways.clear();
        self.ways.resize(2 * ways.len(), 0);
        for (k, w) in ways.iter().enumerate() {
            for n in [w.from, w.to] {
                let at = &mut self.offsets[n as usize + 1];
                self.ways[*at as usize] = k as u32;
                *at += 1;
            }
        }
    }

    fn of(&self, n: u32) -> impl Iterator<Item = u32> + '_ {
        self.ways[self.offsets[n as usize] as usize..self.offsets[n as usize + 1] as usize].iter().copied()
    }
}

fn root(up: &mut [u32], mut x: u32) -> u32 {
    while up[x as usize] != x {
        up[x as usize] = up[up[x as usize] as usize];
        x = up[x as usize];
    }
    x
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
    // The node each instruction starts in.
    let mut node_of: Vec<u32> = Vec::with_capacity(code.insts.len());
    let mut first_node = Vec::with_capacity(code.blocks.len() + 1);
    let mut preds: Vec<(u32, u32)> = Vec::new();
    for (bi, b) in code.blocks.iter().enumerate() {
        first_node.push(nodes.len() as u32);
        let (mut start, mut call, mut leaves) = (use_pos(b.start), None, None);
        let weight = weight(b.loop_depth, b.cold);
        for i in b.start..b.end {
            node_of.push(nodes.len() as u32);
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
    debug_assert_eq!(node_of.len(), code.insts.len());
    let node_at = |p: u32| {
        let n = node_of[p as usize / 2] as usize;
        n + usize::from(nodes[n].end < p)
    };
    // The rare nodes other ones lead to: a value that lives on there is stored on the way.
    let entered: Vec<bool> = nodes
        .iter()
        .map(|n| n.cold && preds.of(n.block as usize).iter().any(|&b| !code.blocks[b as usize].cold))
        .collect();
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

    // A value's entry for each node, of the list of the value looked at.
    let mut local: Vec<u32> = nodes.iter().map(|n| if n.cold { RARE } else { NONE }).collect();
    let mut found: Vec<(u32, Piece)> = Vec::new();
    let (mut live, mut ways, mut used_in, mut held) = (Vec::<Live>::new(), Vec::<Way>::new(), Vec::<u32>::new(), Vec::<Held>::new());
    let mut rare_in: Vec<u32> = Vec::new();
    let (mut room, mut ends) = (Room::default(), Ends::default());
    let mut plans: Vec<Plan> = Vec::new();
    // The registers with room at the most references.
    let mut best: Vec<(f64, usize, PReg)> = Vec::new();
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
        live.clear();
        live.push(Live { node: NONE, live_in: false, made: false, start: 0, end: 0, refs: None, gain: 0.0 });
        rare_in.clear();
        for &(s, e) in &seg_items[seg_offsets[vi] as usize..seg_offsets[vi + 1] as usize] {
            let mut n = node_at(s);
            while n < nodes.len() && nodes[n].start <= e {
                let node = &nodes[n];
                let made = n as u32 == made_node;
                if node.cold {
                    if entered[n] && s <= node.start && !made {
                        rare_in.push(n as u32);
                    }
                    n += 1;
                    continue;
                }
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
        let mut odd = false;
        for &k in mine {
            let r = all[k as usize];
            let i = r.inst as usize;
            let (first, last) = match r.kind {
                OperandKind::Use => (use_pos(i), if r.late { def_pos(i) } else { use_pos(i) }),
                OperandKind::Def => (def_pos(i), def_pos(i)),
                OperandKind::Mod => (use_pos(i), def_pos(i)),
            };
            let n = node_at(first);
            if nodes[n].cold {
                continue;
            }
            odd |= n != node_at(last) || local[n] == NONE;
            if odd {
                break;
            }
            let l = &mut live[local[n] as usize];
            let (a, b) = l.refs.get_or_insert((first, last));
            (*a, *b) = ((*a).min(first), (*b).max(last));
            l.gain += nodes[n].weight * if r.kind == OperandKind::Mod { 2.0 } else { 1.0 };
        }
        for l in &mut live[1..] {
            // What is loaded is there for a branch out of the middle too.
            if let (Some(j), Some((first, _)), true) = (nodes[l.node as usize].leaves, &mut l.refs, l.live_in) {
                *first = (*first).min(use_pos(j as usize));
            }
        }
        ways.clear();
        for (to, node) in (1u32..).zip(&live[1..]).filter(|(_, l)| l.live_in).map(|(to, l)| (to, l.node)).chain(rare_in.iter().map(|&n| (RARE, n))) {
            let n = &nodes[node as usize];
            let mut way = |m: u32| {
                let from = local[m as usize];
                odd |= from == NONE;
                if from != RARE || to != RARE {
                    ways.push(Way { from, to, cost: n.weight.min(nodes[m as usize].weight), nodes: (m, node) });
                }
            };
            match n.call {
                Some(_) => way(node - 1),
                None => preds.of(n.block as usize).iter().for_each(|&b| way(last_node(b as usize))),
            }
        }
        for l in &live[1..] {
            local[l.node as usize] = NONE;
        }
        if odd {
            continue;
        }

        // ----- pieces -----
        used_in.clear();
        used_in.extend((1u32..).zip(&live[1..]).filter(|(_, l)| l.refs.is_some()).map(|(k, _)| k));
        held.clear();
        held.resize(live.len(), Held::default());
        ends.collect(live.len(), &ways);
        for _ in 0..ROUNDS {
            plans.clear();
            room.picked.clear();
            best.clear();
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
            for &(_, _, r) in best.iter().take(CLOSER) {
                let bit = r.bit();
                let list = &assigned[bit as usize];
                let free = |s: u32, e: u32| !overlaps(list, s, e) && !clobbered(r, s, e);
                let Room { spots, up, within, .. } = &mut room;
                spots.clear();
                spots.extend(live.iter().zip(&held).map(|(l, h)| {
                    if l.node == NONE || h.reg.is_some() {
                        return Spot::default();
                    }
                    let (until, from, between) = if busy[l.node as usize] >> bit & 1 == 0 {
                        (true, true, true)
                    } else if let Some((a, b)) = l.refs {
                        let mid = free(a, b);
                        (mid && free(l.start, b), mid && free(a, l.end), mid)
                    } else {
                        let all = free(l.start, l.end);
                        (all, all, false)
                    };
                    Spot { until, from, kept: until || from || between, ..Spot::default() }
                }));
                up.clear();
                up.extend(0..live.len() as u32);
                within.clear();
                for w in &ways {
                    let inside = spots[w.from as usize].from
                        && spots[w.to as usize].until
                        && nodes[w.nodes.1 as usize].call.is_none_or(|c| clobbers[bit as usize].binary_search(&def_pos(c as usize)).is_err());
                    within.push(inside);
                    if inside {
                        let (a, b) = (root(up, w.from), root(up, w.to));
                        up[a as usize] = b;
                        spots[w.to as usize].ins += 1;
                        spots[w.from as usize].outs += 1;
                    }
                }
                room.trim(&live, &ways, &ends);
                let Room { spots, up, within, groups, picked, .. } = &mut room;
                groups.clear();
                groups.resize(live.len(), Group { gain: 0.0, exits: 0.0, can_store: true, stores: false, maker: NONE });
                for n in (1..live.len()).filter(|&n| spots[n].kept) {
                    let g = &mut groups[root(up, n as u32) as usize];
                    g.gain += live[n].gain;
                    if live[n].made {
                        g.maker = n as u32;
                    } else if spots[n].ins == 0 {
                        g.gain -= nodes[live[n].node as usize].weight;
                    }
                }
                for (w, &inside) in ways.iter().zip(within.iter()) {
                    let (from, to) = (spots[w.from as usize], spots[w.to as usize]);
                    if inside && from.kept && to.kept {
                        continue;
                    }
                    if to.kept && to.ins != 0 {
                        groups[root(up, w.to) as usize].gain -= w.cost;
                    }
                    if from.kept {
                        let g = &mut groups[root(up, w.from) as usize];
                        g.exits += w.cost;
                        g.can_store &= from.from;
                        spots[w.from as usize].leaving = true;
                    }
                }
                for g in groups.iter_mut() {
                    if g.maker != NONE && g.exits > 0.0 {
                        let made = nodes[live[g.maker as usize].node as usize].weight;
                        g.stores = g.can_store && g.exits < made;
                        g.gain -= if g.stores { g.exits } else { made };
                    }
                    if info.callee_saved.contains(r) && !used.contains(r) {
                        g.gain -= 2.0;
                    }
                }
                let first = picked.len();
                for n in (1..live.len()).filter(|&n| spots[n].kept) {
                    let g = root(up, n as u32);
                    let (of, s) = (&groups[g as usize], &spots[n]);
                    if of.gain > 0.5 {
                        picked.push((g, n as u32, s.ins != 0, s.outs != 0 || of.stores && s.leaving));
                    }
                }
                picked[first..].sort_by_key(|p| p.0);
                let mut at = first;
                for same in picked[first..].chunk_by(|a, b| a.0 == b.0) {
                    let of = &groups[same[0].0 as usize];
                    plans.push(Plan { gain: of.gain, reg: r, nodes: at..at + same.len(), stores: of.stores });
                    at += same.len();
                }
            }
            plans.sort_by(|a, b| b.gain.total_cmp(&a.gain));
            let mut taken = false;
            for p in &plans {
                let nodes = &room.picked[p.nodes.clone()];
                if nodes.iter().any(|n| held[n.1 as usize].reg.is_some()) {
                    continue;
                }
                taken = true;
                if info.callee_saved.contains(p.reg) {
                    used.insert(p.reg);
                }
                let bit = p.reg.bit() as usize;
                for &(_, n, enters, leaves) in nodes {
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
            if !taken || live[1..].iter().zip(&held[1..]).all(|(l, h)| h.reg.is_some() || l.gain < 1.0) {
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
            let (m, n) = (&nodes[w.nodes.0 as usize], &nodes[w.nodes.1 as usize]);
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
