//! Chooses the register of the bytecode for every register of the IR.
//!
//! Registers that must be consecutive form a node and are placed together. Registers that are alive
//! at the same time never share a place, except both sides of a `Copy`. A call runs its callee
//! frame over everything above its window, so what is alive across the call lives below it.
use super::fold::movable;
use super::live::{Bits, Live, Row, Set};
use super::rewrite::{runs, Work};
use crate::ir::{Op, Reg};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Loc {
    Unused,
    Reg(u8),
    /// A register past the 8 bit operands, reached with `MoveFrom` and `MoveTo`.
    Wide(u16),
}

/// What a call or an operation with open values asks of the registers around it.
pub(super) struct Window {
    pub at: usize,
    /// The lowest register the operation takes over: nothing that survives it may sit there or above.
    pub anchor: Reg,
    /// The registers the callee takes over.
    pub members: Vec<Reg>,
}

impl Window {
    /// What is alive afterwards.
    fn survivors<'a>(&'a self, live: &'a Live) -> impl Iterator<Item = Reg> + 'a {
        live.out(self.at).iter().filter(|r| !live.defs[self.at].contains(r))
    }
}

pub(super) enum Failure {
    /// These windows cannot be placed. Instructions of the work list.
    Windows(Vec<usize>),
    Exhausted(String),
}

pub(super) struct Assignment {
    pub loc: Vec<Loc>,
    /// The narrow registers in use.
    pub used: usize,
    /// The highest wide register plus one, or zero.
    pub wide: usize,
    /// Calls run raised above every register instead of in windows (see [`allocate`]).
    pub raise: bool,
}

/// The place after the last fixed register of an operation that takes open values.
pub(super) fn fixed_end(op: &Op) -> Option<Reg> {
    match op {
        Op::Call { callee, args, .. } | Op::TailCall { callee, args, .. } => Some(args.regs.last().copied().unwrap_or(*callee)),
        Op::Return { values: a } | Op::Append { items: a, .. } | Op::SetRun { items: a, .. } | Op::Yield { values: a, .. } => a.regs.last().copied(),
        _ => None,
    }
}

pub(super) fn windows(w: &Work) -> Vec<Window> {
    let mut out = vec![];
    for (at, inst) in w.f.code.iter().enumerate() {
        let (anchor, members) = match &inst.op {
            // A callee may take its receiver out of its place below the callee.
            Op::Call { callee, receiver, args, .. } => {
                let mut members: Vec<Reg> = receiver.iter().copied().collect();
                members.push(*callee);
                members.extend(&args.regs);
                (receiver.unwrap_or(*callee), members)
            }
            Op::Construct { class, args, .. } => (*class, std::iter::once(*class).chain(args.iter().copied()).collect()),
            Op::ForInNext { at: base, .. } => (base + 3, vec![]),
            op if op.open().1 => match w.outs.get(&at) { Some(&a) => (a, vec![]), None => continue },
            _ => continue,
        };
        out.push(Window { at, anchor, members });
    }
    out
}

/// Whether an operation may write a register that it also reads.
fn shares(op: &Op) -> bool {
    matches!(op, Op::Copy { .. } | Op::Const { .. } | Op::Binary { .. } | Op::Negate { .. } | Op::Truth { .. } | Op::Compare { .. } | Op::IsKind { .. }
        | Op::Length { .. } | Op::GetIndex { .. } | Op::GetField { .. } | Op::GetCell { .. } | Op::NewCell { .. } | Op::Concat { .. }
        | Op::Closure { .. } | Op::GetGlobal { .. } | Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::Running { .. } | Op::Call { .. }
        | Op::TailCall { .. } | Op::Return { .. } | Op::Yield { .. } | Op::Varargs { .. } | Op::ForPrep { .. } | Op::ForLoop { .. }
        | Op::ForInPrep { .. } | Op::ForInNext { .. } | Op::ForInLoop { .. } | Op::Clear { .. } | Op::Enter { .. })
}

pub(super) struct Graph {
    /// Words in a row of the matrix, which a graph of at most [`MATRIX`] registers is: row `v`,
    /// `bits[v * words..(v + 1) * words]`, holds the registers that may not share a place with
    /// `v`. Zero without one.
    words: usize,
    bits: Vec<u64>,
    /// Without the matrix, the registers that may not share a place with `v` are
    /// `adj[start[v]..start[v + 1]]`, maybe more than once.
    start: Vec<u32>,
    adj: Vec<u32>,
    /// The pairs, while the graph is built.
    edges: Vec<(u32, u32)>,
    hints: Vec<Vec<u32>>,
}

/// The most registers whose graph is a bit matrix (8 MiB).
const MATRIX: usize = 1 << 13;

impl Graph {
    fn new(regs: usize) -> Self {
        let words = if regs <= MATRIX { regs.div_ceil(64) } else { 0 };
        Self { words, bits: vec![0; regs * words], start: vec![], adj: vec![], edges: vec![], hints: vec![vec![]; regs] }
    }

    fn edge(&mut self, a: Reg, b: Reg) {
        if a == b { return; }
        if self.words != 0 {
            self.bits[a * self.words + b / 64] |= 1 << (b % 64);
        } else {
            self.edges.push((a as u32, b as u32));
        }
    }

    /// Edges from `a` to the registers of `set` but those of `but`.
    fn edges(&mut self, a: Reg, set: Set<'_>, but: [Option<Reg>; 2]) {
        if self.words == 0 {
            for v in set.iter() { if !but.contains(&Some(v)) { self.edge(a, v); } }
            return;
        }
        let row = &mut self.bits[a * self.words..(a + 1) * self.words];
        let had = but.map(|x| x.map(|x| (x, row[x / 64] >> (x % 64) & 1 != 0)));
        match set {
            Set::Bits(set) => row.iter_mut().zip(set.words()).for_each(|(r, s)| *r |= s),
            // Repeated bits cost less than merging the sorted lists and filtering each edge.
            Set::Lists(used, shown) => {
                for &r in used.iter().chain(shown) { row[r as usize / 64] |= 1 << (r % 64); }
            }
        }
        for (x, had) in had.into_iter().flatten() {
            if !had { row[x / 64] &= !(1 << (x % 64)); }
        }
    }

    fn neighbors(&self, v: Reg) -> impl Iterator<Item = usize> + '_ {
        let (row, list) = if self.words != 0 {
            (&self.bits[v * self.words..(v + 1) * self.words], &[][..])
        } else {
            (&[][..], &self.adj[self.start[v] as usize..self.start[v + 1] as usize])
        };
        Row::of(row).iter().chain(list.iter().map(|&u| u as usize))
    }

    fn finish(&mut self, regs: usize) {
        if self.words != 0 {
            let w = self.words;
            for a in 0..regs {
                for k in 0..w {
                    let mut rest = self.bits[a * w + k];
                    while rest != 0 {
                        let b = k * 64 + rest.trailing_zeros() as usize;
                        rest &= rest - 1;
                        self.bits[b * w + a / 64] |= 1 << (a % 64);
                    }
                }
            }
            for a in 0..regs { self.bits[a * w + a / 64] &= !(1 << (a % 64)); }
            return;
        }
        let mut start = vec![0u32; regs + 1];
        for &(a, b) in &self.edges {
            start[a as usize + 1] += 1;
            start[b as usize + 1] += 1;
        }
        for v in 0..regs { start[v + 1] += start[v]; }
        let mut fill = start.clone();
        let mut adj = vec![0u32; self.edges.len() * 2];
        for &(a, b) in &self.edges {
            adj[fill[a as usize] as usize] = b;
            fill[a as usize] += 1;
            adj[fill[b as usize] as usize] = a;
            fill[b as usize] += 1;
        }
        self.edges = Vec::new();
        self.start = start;
        self.adj = adj;
    }
}

/// What may not share a place, and the copies that would rather do so. An error when it is more than `most` pairs
/// of registers, for functions without a bit matrix.
pub(super) fn graph(w: &Work, live: &Live, most: usize) -> Result<Graph, String> {
    let regs = w.f.regs;
    let mut g = Graph::new(regs);
    for (at, inst) in w.f.code.iter().enumerate() {
        let copy = match inst.op { Op::Copy { dst, src } => Some((dst, src)), _ => None };
        if let Some((d, s)) = copy {
            g.hints[d].push(s as u32);
            g.hints[s].push(d as u32);
        }
        let strict = !shares(&inst.op);
        // The next operation copies the result to `v`: holding it there one operation early only
        // shows a named variable its new value early. (A copy that feeds a copy keeps its source,
        // whose register the encoder clears once a variable holds the value.)
        let fed = match w.f.code.get(at + 1).map(|i| &i.op) {
            Some(&Op::Copy { dst, src }) if copy.is_none() && crate::ir::successors(at, &inst.op).eq([at + 1]) => Some((src, dst)),
            _ => None,
        };
        for &d in &live.defs[at] {
            let but = |pair: Option<(Reg, Reg)>| pair.filter(|&(a, _)| a == d).map(|(_, b)| b);
            g.edges(d, live.out(at), [but(copy), but(fed)]);
            for &other in &live.defs[at] { g.edge(d, other); }
            if strict { for &u in &live.uses[at] { g.edge(d, u); } }
        }
        if g.edges.len() > most { return Err(format!("{}, line {}: too many registers are alive at once", w.f.name, inst.at.line)); }
    }
    let entry: Vec<Reg> = live.entering(0).iter().collect();
    for &a in &entry { g.edges(a, live.entering(0), [Some(a), None]); }
    let handlers: BTreeSet<(usize, Reg)> = live.caught.iter().flatten().map(|h| (h.at, h.value)).collect();
    for (at, value) in handlers { g.edges(value, live.entering(at), [Some(value), None]); }
    g.finish(regs);
    for list in &mut g.hints {
        list.sort_unstable();
        list.dedup();
    }
    Ok(g)
}

struct Node {
    lo: Reg,
    len: usize,
    start: usize,
}

type Mask = [u64; 4];

fn blocked(mask: &Mask, reg: usize) -> bool { reg >= 256 || mask[reg / 64] >> (reg % 64) & 1 != 0 }

/// Group registers that have to move together.
fn nodes(w: &Work) -> (Vec<Node>, Vec<usize>) {
    let regs = w.f.regs;
    let mut link = vec![false; regs + 1];
    for inst in &w.f.code {
        for (first, len) in runs(&inst.op) { (first..first + len - 1).for_each(|r| link[r] = true); }
    }
    for &r in &w.pairs { link[r] = true; }
    for (&at, &anchor) in &w.anchors {
        let op = &w.f.code[at].op;
        if op.open().0 { if let Some(last) = fixed_end(op) { if last + 1 == anchor { link[last] = true; } } }
    }

    let mut node_of = vec![0usize; regs];
    let mut nodes: Vec<Node> = vec![];
    for v in 0..regs {
        if v > 0 && link[v - 1] {
            node_of[v] = nodes.len() - 1;
            nodes[node_of[v]].len += 1;
        } else {
            node_of[v] = nodes.len();
            nodes.push(Node { lo: v, len: 1, start: usize::MAX });
        }
    }
    (nodes, node_of)
}

/// Conservatively assign intervals under high register pressure. Calls run
/// raised, so no window can overwrite the caller. Leave constrained cases to the graph allocator.
pub(super) fn intervals(w: &Work, live: &Live, limit: usize) -> Option<Assignment> {
    let f = &w.f;
    if f.params > limit || f.regs > MATRIX || !super::raisable(w) { return None; }
    let (mut nodes, node_of) = nodes(w);
    let mut narrow: Vec<_> = nodes.iter().map(|node| node.lo < f.params || node.len > 1).collect();
    let mut ends = vec![0; nodes.len()];
    let mut touch = |r: Reg, at: usize| {
        let n = node_of[r];
        nodes[n].start = nodes[n].start.min(at);
        ends[n] = ends[n].max(at + 1);
    };
    for r in 0..f.params { touch(r, 0); }
    for (at, inst) in f.code.iter().enumerate() {
        // A throw writes the handler's narrow operand even when the catch body never reads it.
        // Keep it distinct from every register live on entry to that body.
        if let Op::Enter { value, handler, .. } = inst.op {
            narrow[node_of[value]] = true;
            touch(value, handler);
        }
        for &r in live.defs[at].iter().chain(&live.uses[at]) { touch(r, at); }
    }
    // Inside a block a live value either has another use there or survives its end. Both
    // boundaries count, including loop back edges, so an interval can only overstate liveness.
    for at in live.starts() {
        for r in live.entering(at).iter() { touch(r, at); }
        if at != 0 { for r in live.out(at - 1).iter() { touch(r, at - 1); } }
    }
    let last = f.code.len().checked_sub(1)?;
    for r in live.out(last).iter() { touch(r, last); }
    for local in &f.locals {
        let to = local.to.min(f.code.len());
        if local.from < to { touch(local.reg, local.from); touch(local.reg, to - 1); }
    }

    // Reserve a strip for consecutive runs first. Singles use the remaining registers, replacing
    // the value with the furthest last use when doing so saves a spill on a later instruction.
    let mut order: Vec<_> = (0..nodes.len()).filter(|&n| ends[n] != 0).collect();
    order.sort_unstable_by_key(|&n| (!narrow[n], nodes[n].start, nodes[n].lo));
    let mut loc = vec![Loc::Unused; f.regs];
    let mut until = [0; 256];
    let mut owner = [0; 256];
    let (mut reserved, mut used, mut wide) = (0, 0, 256);
    for n in order {
        let node = &nodes[n];
        let fixed = node.lo < f.params;
        if narrow[n] {
            let mut base = if fixed { node.lo } else { 0 };
            loop {
                if base + node.len > limit { return None; }
                let Some(i) = until[base..base + node.len].iter().rposition(|&end| end > node.start) else { break };
                if fixed { return None; }
                base += i + 1;
            }
            until[base..base + node.len].fill(ends[n]);
            for j in 0..node.len { loc[node.lo + j] = Loc::Reg((base + j) as u8); }
            reserved = reserved.max(base + node.len);
            used = reserved;
            continue;
        }
        let free = until[reserved..limit].iter().position(|&end| end <= node.start).map(|p| reserved + p);
        let slot = free.or_else(|| (reserved..limit).max_by_key(|&p| until[p]).filter(|&p| until[p] > ends[n]));
        let mut spill = node.lo;
        if let Some(p) = slot {
            spill = owner[p];
            loc[node.lo] = Loc::Reg(p as u8);
            owner[p] = node.lo;
            until[p] = ends[n];
            used = used.max(p + 1);
            if free.is_some() { continue; }
        }
        loc[spill] = Loc::Wide(wide as u16);
        wide += 1;
    }
    Some(Assignment { loc, used, wide: if wide == 256 { 0 } else { wide }, raise: true })
}

/// Places every register, using at most `limit` narrow registers. Registers that do not fit move to
/// wide ones when `spill` allows it. With `raise`, calls give no windows: each runs with register 0
/// raised above everything the frame keeps, so what survives it may be anywhere.
pub(super) fn allocate(w: &Work, live: &Live, g: &Graph, limit: usize, spill: bool, raise: bool) -> Result<Assignment, Failure> {
    let regs = w.f.regs;
    let params = w.f.params;
    let wins = if raise { Vec::new() } else { windows(w) };
    let (mut nodes, node_of) = nodes(w);
    let mut referenced = vec![false; regs];
    // Only a register live for the first time can move a start.
    let mut seen = Bits::new(regs);
    for at in 0..w.f.code.len() {
        for &r in live.defs[at].iter().chain(&live.uses[at]) { referenced[r] = true; }
        let n = &mut nodes;
        let mut touch = |r: usize| {
            let node = &mut n[node_of[r]];
            node.start = node.start.min(at);
        };
        live.defs[at].iter().for_each(|&r| touch(r));
    }
    for at in live.starts() {
        live.entering(at).each_new(&mut seen, |r| {
            let node = &mut nodes[node_of[r]];
            node.start = node.start.min(at);
        });
    }
    // A variable that debuggers show can start in the middle of a block.
    for l in &w.f.locals {
        let node = &mut nodes[node_of[l.reg]];
        if l.from < l.to.min(w.f.code.len()) { node.start = node.start.min(l.from); }
    }
    // A handler receives a value, also when it has no use for it.
    for (at, value) in live.caught.iter().flatten().chain(&w.f.frame_handler).map(|h| (h.at, h.value)) {
        referenced[value] = true;
        let node = &mut nodes[node_of[value]];
        node.start = node.start.min(at);
    }

    let mut pinned = vec![false; regs];
    for h in live.caught.iter().flatten() { pinned[h.value] = true; }
    if let Some(h) = w.f.frame_handler { pinned[h.value] = true; }
    for &a in w.anchors.values().chain(w.outs.values()) { pinned[a] = true; }
    for inst in &w.f.code {
        if let Op::Enter { value, .. } = inst.op { pinned[value] = true; }
    }
    let mut anchored = vec![false; nodes.len()];
    let mut survives: Vec<Vec<u32>> = vec![vec![]; regs];
    let mut masks: Vec<Mask> = vec![];
    let mut anchors_in: Vec<Vec<usize>> = vec![vec![]; nodes.len()];
    for (n, win) in wins.iter().enumerate() {
        let node = node_of[win.anchor];
        anchored[node] = true;
        anchors_in[node].push(n);
        for s in win.survivors(live) {
            pinned[s] = true;
            survives[s].push(n as u32);
        }
    }

    // The windows to move: those that are in trouble, or else those that hold a value they need elsewhere.
    let to_move = |bad: Vec<usize>, near: Vec<Reg>| {
        let near: BTreeSet<usize> = near.iter().map(|&r| node_of[r]).collect();
        let others = near.iter().flat_map(|&n| anchors_in[n].iter().map(|&k| wins[k].at)).collect();
        let mut out = if bad.iter().any(|&at| movable(w, at)) { bad } else { [bad, others].concat() };
        out.sort_unstable();
        out.dedup();
        out
    };
    let mut loc = vec![Loc::Unused; regs];
    let mut done = vec![false; nodes.len()];
    let name = &w.f.name;
    for (n, node) in nodes.iter().enumerate() {
        if node.lo >= params { continue; }
        if node.lo + node.len > 256 { return Err(Failure::Exhausted(format!("{name}: parameters and the registers behind them need more than 256 registers"))); }
        (node.lo..node.lo + node.len).for_each(|v| loc[v] = Loc::Reg(v as u8));
        done[n] = true;
    }
    let mut order: Vec<usize> = (0..nodes.len()).filter(|&n| !done[n]).collect();
    order.sort_by_key(|&n| (anchored[n], nodes[n].start, nodes[n].lo));
    // Raised, nothing but runs and pinned values needs a narrow register: they go first, and the
    // others take what is left before they move to wide ones.
    if raise { order.sort_by_key(|&n| nodes[n].len == 1 && !pinned[nodes[n].lo]); }

    let mut slots = 0usize;
    for n in order {
        let node = &nodes[n];
        let members = node.lo..node.lo + node.len;
        if node.len == 1 && !referenced[node.lo] { continue; }
        masks.clear();
        masks.extend(members.clone().map(|v| {
            let mut m: Mask = [0; 4];
            for u in g.neighbors(v) {
                if let Loc::Reg(c) = loc[u] { m[c as usize / 64] |= 1 << (c % 64); }
            }
            m
        }));
        let top = limit.saturating_sub(node.len);
        let mut low = 0usize;
        for &win in &anchors_in[n] {
            let (win, j) = (&wins[win], wins[win].anchor - node.lo);
            for s in win.survivors(live) {
                if let Loc::Reg(c) = loc[s] { low = low.max((c as usize + 1).saturating_sub(j)); }
            }
        }
        let mut high = top;
        for (j, v) in members.clone().enumerate() {
            for win in survives[v].iter().map(|&n| n as usize) {
                if let Loc::Reg(a) = loc[wins[win].anchor] { high = high.min((a as usize).saturating_sub(1 + j)); }
            }
        }
        let fits = |base: usize| masks.iter().enumerate().all(|(j, mask)| !blocked(mask, base + j));
        let preferred = members.clone().enumerate().find_map(|(j, v)| {
            g.hints[v].iter().filter_map(|&h| match loc[h as usize] { Loc::Reg(c) => (c as usize).checked_sub(j), _ => None })
                .find(|&base| (low..=high).contains(&base) && fits(base))
        });
        let found = preferred.or_else(|| (low..=high.min(top)).find(|&base| fits(base)));
        match found {
            Some(base) => members.enumerate().for_each(|(j, v)| loc[v] = Loc::Reg((base + j) as u8)),
            None if node.len == 1 && spill && !pinned[node.lo] => {
                loc[node.lo] = Loc::Wide(256 + slots as u16);
                slots += 1;
            }
            None => {
                if (0..=top).any(|base| fits(base)) {
                    let mut bad: Vec<usize> = anchors_in[n].iter().map(|&k| wins[k].at).collect();
                    bad.extend(members.flat_map(|v| survives[v].iter().map(|&k| wins[k as usize].at)));
                    let near = anchors_in[n].iter().flat_map(|&k| wins[k].survivors(live)).collect();
                    return Err(Failure::Windows(to_move(bad, near)));
                }
                let at = anchors_in[n].first().map_or_else(
                    || w.f.code.iter().position(|i| i.op.writes(node.lo)).unwrap_or(0), |&k| wins[k].at);
                let line = w.f.code[at].at.line;
                return Err(Failure::Exhausted(format!(
                    "{name}, line {line}: more than {limit} registers are alive at once{}", if spill { " across calls" } else { "" })));
            }
        }
    }

    // Windows were placed last. A value that a call leaves in one stays there if it can.
    for inst in &w.f.code {
        let Op::Copy { dst, src } = inst.op else { continue };
        let (Loc::Reg(from), Loc::Reg(to)) = (loc[src], loc[dst]) else { continue };
        let node = node_of[dst];
        if from == to || dst < params || nodes[node].len != 1 || anchored[node] { continue; }
        let free = g.neighbors(dst).all(|u| loc[u] != Loc::Reg(from))
            && survives[dst].iter().all(|&n| !matches!(loc[wins[n as usize].anchor], Loc::Reg(a) if a <= from));
        let together = |at: u8| g.hints[dst].iter().filter(|&&h| loc[h as usize] == Loc::Reg(at)).count();
        if free && together(from) > together(to) { loc[dst] = Loc::Reg(from); }
    }

    let (mut bad, mut near) = (vec![], vec![]);
    for win in &wins {
        let Loc::Reg(a) = loc[win.anchor] else { continue };
        let inside = win.members.iter().any(|m| live.out(win.at).has(*m) && !live.defs[win.at].contains(m));
        let above = win.survivors(live).any(|s| matches!(loc[s], Loc::Reg(c) if c >= a));
        if inside || above {
            bad.push(win.at);
            near.extend(win.survivors(live).filter(|&s| matches!(loc[s], Loc::Reg(c) if c >= a)));
        }
    }
    if !bad.is_empty() { return Err(Failure::Windows(to_move(bad, near))); }

    let used = loc.iter().filter_map(|l| match l { Loc::Reg(c) => Some(*c as usize + 1), _ => None }).max().unwrap_or(0);
    Ok(Assignment { loc, used, wide: if slots == 0 { 0 } else { 256 + slots }, raise })
}
