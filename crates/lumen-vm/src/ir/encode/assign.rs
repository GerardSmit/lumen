//! Chooses the register of the bytecode for every register of the IR.
//!
//! Registers that must be consecutive form a node and are placed together. Registers that are alive
//! at the same time never share a place, except both sides of a `Copy`. A call runs its callee
//! frame over everything above its window, so what is alive across the call lives below it.
use super::fold::movable;
use super::live::{each_bit, Lists, Live};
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
struct Window {
    at: usize,
    /// The lowest register the operation takes over: nothing that survives it may sit there or above.
    anchor: Reg,
    /// The registers the callee takes over.
    members: Vec<Reg>,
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
    taken: Taken,
}

impl Assignment {
    /// Whether the narrow register `place` holds a value that is read after instruction `at`.
    pub fn kept(&self, at: usize, place: u8) -> bool { blocked(&self.taken.kept(at + 1), usize::from(place)) }
}

/// The place after the last fixed register of an operation that takes open values.
pub(super) fn fixed_end(op: &Op) -> Option<Reg> {
    match op {
        Op::Call { callee, args, .. } | Op::TailCall { callee, args, .. } => Some(args.regs.last().copied().unwrap_or(*callee)),
        Op::Return { values: a } | Op::Append { items: a, .. } | Op::SetRun { items: a, .. } | Op::Yield { values: a, .. } => a.regs.last().copied(),
        _ => None,
    }
}

/// The lowest register that instruction `at` takes over, when it takes everything above it too.
pub(super) fn window(w: &Work, at: usize) -> Option<Reg> {
    match &w.f.code[at].op {
        Op::Call { callee, receiver, .. } => Some(receiver.unwrap_or(*callee)),
        Op::Construct { class, .. } => Some(*class),
        Op::ForInNext { at: base, .. } => Some(base + 3),
        op if op.open().1 => w.outs.get(&at).copied(),
        _ => None,
    }
}

/// In the order of the instructions.
fn windows(w: &Work) -> Vec<Window> {
    let mut out = vec![];
    for (at, inst) in w.f.code.iter().enumerate() {
        let Some(anchor) = window(w, at) else { continue };
        let members = match &inst.op {
            // A callee may take its receiver out of its place below the callee.
            Op::Call { callee, receiver, args, .. } => receiver.iter().chain([callee]).chain(&args.regs).copied().collect(),
            Op::Construct { class, args, .. } => std::iter::once(*class).chain(args.iter().copied()).collect(),
            _ => vec![],
        };
        out.push(Window { at, anchor, members });
    }
    out
}

/// By register: whether the next one must have the place behind it.
pub(super) fn linked(w: &Work) -> Vec<bool> {
    let mut link = vec![false; w.f.regs + 1];
    for inst in &w.f.code {
        for (first, len) in runs(&inst.op) { (first..first + len - 1).for_each(|r| link[r] = true); }
    }
    for &r in &w.pairs { link[r] = true; }
    for (&at, &anchor) in &w.anchors {
        let op = &w.f.code[at].op;
        if op.open().0 { if let Some(last) = fixed_end(op) { if last + 1 == anchor { link[last] = true; } } }
    }
    link
}

/// Whether an operation may write a register that it also reads.
pub(super) fn shares(op: &Op) -> bool {
    matches!(op, Op::Copy { .. } | Op::Const { .. } | Op::Binary { .. } | Op::Negate { .. } | Op::Truth { .. } | Op::Compare { .. }
        | Op::Length { .. } | Op::GetIndex { .. } | Op::GetField { .. } | Op::GetCell { .. } | Op::NewCell { .. } | Op::Concat { .. }
        | Op::Closure { .. } | Op::GetGlobal { .. } | Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::Call { .. }
        | Op::TailCall { .. } | Op::Return { .. } | Op::Yield { .. } | Op::Varargs { .. } | Op::ForPrep { .. } | Op::ForLoop { .. }
        | Op::ForInPrep { .. } | Op::ForInNext { .. } | Op::ForInLoop { .. } | Op::Clear { .. } | Op::Enter { .. })
}

/// Where registers are written, and where their values must stay. A register cannot be in a place
/// that is written while its value stays there, or that holds a value that stays where it is written.
///
/// Position 0 is the start of the function, `at + 1` is instruction `at`, and one position for every
/// value a handler receives follows.
pub(super) struct Conflicts {
    positions: usize,
    /// By register: where it is written.
    writes: Lists<u32>,
    /// By register: the starts of the function and of handlers where it holds a value that is read.
    /// Where else its value stays is in [`Live::kept`].
    arrives: Lists<u32>,
    /// By register: the operations that read it and cannot write a register that they read.
    reads: Lists<u32>,
    /// By register, in order: where it or the other register is written while the value of the one
    /// not written stays, and still both may share a place, because one is copied to the other.
    pairs: Lists<(u32, u32)>,
}

pub(super) fn conflicts(w: &Work, live: &Live) -> Conflicts {
    let (n, regs) = (w.f.code.len(), w.f.regs);
    let (mut writes, mut arrives, mut reads, mut pairs) = (Vec::with_capacity(live.defs.all().len() + 8), vec![], vec![], vec![]);
    for r in live.entering(0) {
        writes.push((r as u32, 0));
        arrives.push((r as u32, 0));
    }
    for (at, inst) in w.f.code.iter().enumerate() {
        let p = at as u32 + 1;
        writes.extend(live.defs[at].iter().map(|&d| (d as u32, p)));
        if !shares(&inst.op) && !live.defs[at].is_empty() { reads.extend(live.uses[at].iter().map(|&u| (u as u32, p))); }
        let pair = match (&inst.op, w.f.code.get(at + 1).map(|i| &i.op)) {
            (&Op::Copy { dst, src }, _) => Some((dst, src)),
            // The next operation copies the result to `dst`: holding it there one operation early only
            // shows a named variable its new value early. (A copy that feeds a copy keeps its source,
            // whose register the encoder clears once a variable holds the value.)
            (op, Some(&Op::Copy { dst, src })) if crate::ir::successors(at, op).eq([at + 1]) && live.defs[at].contains(&src) => Some((src, dst)),
            _ => None,
        };
        if let Some((a, b)) = pair.filter(|(a, b)| a != b) { pairs.extend([(a as u32, (p, b as u32)), (b as u32, (p, a as u32))]); }
    }
    let handlers: BTreeSet<(usize, Reg)> = live.caught.iter().flatten().map(|h| (h.at, h.value)).collect();
    let mut positions = n + 1;
    for (at, value) in handlers {
        writes.push((value as u32, positions as u32));
        arrives.extend(live.entering(at).filter(|&r| r != value).map(|r| (r as u32, positions as u32)));
        positions += 1;
    }
    Conflicts {
        positions, writes: Lists::group(regs, &writes), arrives: Lists::group(regs, &arrives), reads: Lists::group(regs, &reads),
        pairs: Lists::group(regs, &pairs),
    }
}

/// The places taken at a position.
#[derive(Clone, Copy, Default)]
struct At {
    /// By values that stay, where fewer than all 64 positions around it have them there.
    kept: Mask,
    written: Mask,
    read: Mask,
}

/// The places of the registers that have one, by position.
struct Taken {
    at: Vec<At>,
    /// By 64 positions: the places that hold values that stay at every one of them.
    throughout: Vec<Mask>,
    /// By 64 positions: the places written at some of them.
    written: Vec<Mask>,
}

/// The 64 positions that a range reaches, by their number, and which of them are in it.
fn words((from, to): (u32, u32)) -> impl Iterator<Item = (usize, u64)> {
    let (first, last) = (from as usize / 64, to as usize / 64);
    (first..=last).map(move |k| {
        let low = if k == first { !0 << (from % 64) } else { !0 };
        let high = if k == last { !0 >> (63 - to % 64) } else { !0 };
        (k, low & high)
    })
}

impl Taken {
    fn new(positions: usize) -> Self {
        let words = positions.div_ceil(64);
        Self { at: vec![At::default(); positions], throughout: vec![[0; 4]; words], written: vec![[0; 4]; words] }
    }

    fn kept(&self, p: usize) -> Mask { either(&self.at[p].kept, &self.throughout[p / 64]) }

    /// The places register `v` cannot have. `near` is empty.
    fn blocked(&self, v: Reg, live: &Live, c: &Conflicts, loc: &[Loc], near: &mut Vec<(u32, u8)>) -> Mask {
        near.clear();
        near.extend(c.pairs[v].iter().filter_map(|&(p, other)| match loc[other as usize] { Loc::Reg(place) => Some((p, place)), _ => None }));
        // The places taken at `p`, without the one of a register that `v` may share it with.
        let but = |mut mask: Mask, p: u32| {
            if let Ok(k) = near.binary_search_by_key(&p, |n| n.0) { remove(&mut mask, near[k].1); }
            mask
        };
        let mut out = [0; 4];
        for &p in &c.writes[v] {
            let at = &self.at[p as usize];
            out = either(&out, &either(&but(self.kept(p as usize), p), &either(&at.written, &at.read)));
        }
        let stays = live.kept[v].iter().map(|&(from, to)| (from + 1, to + 1)).chain(c.arrives[v].iter().map(|&p| (p, p)));
        for (k, bits) in stays.flat_map(words) {
            let some = &self.written[k];
            if (0..4).all(|w| some[w] & !out[w] == 0) { continue; }
            if bits == !0 && near.get(near.partition_point(|n| (n.0 as usize) < k * 64)).is_none_or(|n| n.0 as usize / 64 != k) {
                out = either(&out, some);
                continue;
            }
            for p in each_bit(k, bits) { out = either(&out, &but(self.at[p].written, p as u32)); }
        }
        for &p in &c.reads[v] { out = either(&out, &self.at[p as usize].written); }
        out
    }

    /// Register `v` gets `place`.
    fn take(&mut self, v: Reg, place: u8, live: &Live, c: &Conflicts) {
        for &p in &c.writes[v] {
            insert(&mut self.at[p as usize].written, place);
            insert(&mut self.written[p as usize / 64], place);
        }
        let stays = live.kept[v].iter().map(|&(from, to)| (from + 1, to + 1)).chain(c.arrives[v].iter().map(|&p| (p, p)));
        for (k, bits) in stays.flat_map(words) {
            if bits == !0 { insert(&mut self.throughout[k], place); } else { for p in each_bit(k, bits) { insert(&mut self.at[p].kept, place); } }
        }
        for &p in &c.reads[v] { insert(&mut self.at[p as usize].read, place); }
    }

    /// The places of the values that survive instruction `at`.
    fn surviving(&self, at: usize, live: &Live, c: &Conflicts, loc: &[Loc]) -> Mask {
        let mut out = self.kept(at + 1);
        for &d in &live.defs[at] {
            let Loc::Reg(place) = loc[d] else { continue };
            let mut other = c.pairs[d].iter().filter(|&&(p, _)| p as usize == at + 1).map(|&(_, other)| other as usize);
            if !other.any(|r| loc[r] == Loc::Reg(place) && live.survives(at, r)) { remove(&mut out, place); }
        }
        out
    }
}

struct Node {
    lo: Reg,
    len: usize,
    start: usize,
}

/// A set of narrow registers.
type Mask = [u64; 4];

fn either(a: &Mask, b: &Mask) -> Mask { [a[0] | b[0], a[1] | b[1], a[2] | b[2], a[3] | b[3]] }
fn insert(mask: &mut Mask, reg: u8) { mask[reg as usize / 64] |= 1 << (reg % 64); }
fn remove(mask: &mut Mask, reg: u8) { mask[reg as usize / 64] &= !(1 << (reg % 64)); }
fn highest(mask: &Mask) -> Option<usize> { (0..4).rev().find(|&w| mask[w] != 0).map(|w| w * 64 + 63 - mask[w].leading_zeros() as usize) }

fn blocked(mask: &Mask, reg: usize) -> bool { reg >= 256 || mask[reg / 64] >> (reg % 64) & 1 != 0 }

/// The instructions from which a function goes on after a window that cannot be placed, to find the
/// others at once: it takes longer to start over than a few copies more cost.
const LARGE: usize = 1_000;

/// Places every register, using at most `limit` narrow registers. Registers that do not fit move to
/// wide ones when `spill` allows it. With `raise`, calls give no windows: each runs with register 0
/// raised above everything the frame keeps, so what survives it may be anywhere.
pub(super) fn allocate(w: &Work, live: &Live, c: &Conflicts, limit: usize, spill: bool, raise: bool) -> Result<Assignment, Failure> {
    let regs = w.f.regs;
    let params = w.f.params;
    let wins = if raise { Vec::new() } else { windows(w) };

    let link = linked(w);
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
    let mut referenced = vec![false; regs];
    for &r in live.defs.all().iter().chain(live.uses.all()) { referenced[r] = true; }
    for (r, &at) in live.first.iter().enumerate() {
        let node = &mut nodes[node_of[r]];
        node.start = node.start.min(at as usize);
    }
    // A handler receives a value, also when it has no use for it.
    for (at, value) in live.caught.iter().flatten().chain(&w.f.frame_handler).map(|h| (h.at, h.value)) {
        referenced[value] = true;
        let node = &mut nodes[node_of[value]];
        node.start = node.start.min(at);
    }

    // By 64 positions: the windows, and those whose anchor has a place.
    let (mut open, mut anchored_at) = (vec![0u64; c.positions.div_ceil(64)], vec![0u64; c.positions.div_ceil(64)]);
    for win in &wins { open[(win.at + 1) / 64] |= 1 << ((win.at + 1) % 64); }
    let survived = |v: Reg, among: &[u64]| -> Vec<usize> {
        let near = live.kept[v].iter().map(|&(from, to)| (from + 1, to + 1)).flat_map(words);
        near.flat_map(|(k, bits)| each_bit(k, bits & among[k])).map(|p| p - 1).filter(|&at| !live.defs[at].contains(&v)).collect()
    };
    let window = |at: usize| wins.binary_search_by_key(&at, |win| win.at).ok().map(|k| &wins[k]);
    let mut held = vec![false; regs];
    for h in live.caught.iter().flatten() { held[h.value] = true; }
    if let Some(h) = w.f.frame_handler { held[h.value] = true; }
    for &a in w.anchors.values().chain(w.outs.values()) { held[a] = true; }
    for inst in &w.f.code {
        if let Op::Enter { value, .. } = inst.op { held[value] = true; }
    }
    let pinned = |v: Reg| held[v] || !survived(v, &open).is_empty();
    let mut anchors_in: Vec<Vec<usize>> = vec![vec![]; nodes.len()];
    for (n, win) in wins.iter().enumerate() { anchors_in[node_of[win.anchor]].push(n); }

    // The windows to move: those that are in trouble, or else those that hold a value they need elsewhere.
    let to_move = |bad: Vec<usize>, near: &dyn Fn(Reg) -> bool| {
        let others = || -> Vec<usize> { (0..regs).filter(|&r| near(r)).flat_map(|r| anchors_in[node_of[r]].iter().map(|&k| wins[k].at)).collect() };
        let mut out = if bad.iter().any(|&at| movable(w, at)) { bad } else { [bad, others()].concat() };
        out.sort_unstable();
        out.dedup();
        out
    };
    let mut loc = vec![Loc::Unused; regs];
    let mut taken = Taken::new(c.positions);
    let mut done = vec![false; nodes.len()];
    let name = &w.f.name;
    for (n, node) in nodes.iter().enumerate() {
        if node.lo >= params { continue; }
        if node.lo + node.len > 256 { return Err(Failure::Exhausted(format!("{name}: parameters and the registers behind them need more than 256 registers"))); }
        for v in node.lo..node.lo + node.len {
            loc[v] = Loc::Reg(v as u8);
            taken.take(v, v as u8, live, c);
        }
        for &k in &anchors_in[n] { anchored_at[(wins[k].at + 1) / 64] |= 1 << ((wins[k].at + 1) % 64); }
        done[n] = true;
    }
    let mut order: Vec<usize> = (0..nodes.len()).filter(|&n| !done[n]).collect();
    order.sort_by_key(|&n| (!anchors_in[n].is_empty(), nodes[n].start, nodes[n].lo));
    // Raised, nothing but runs and pinned values needs a narrow register: they go first, and the
    // others take what is left before they move to wide ones.
    if raise { order.sort_by_cached_key(|&n| nodes[n].len == 1 && !pinned(nodes[n].lo)); }

    let mut slots = 0usize;
    let (mut masks, mut near) = (Vec::new(), Vec::new());
    let mut stuck: Vec<usize> = Vec::new();
    for n in order {
        let node = &nodes[n];
        let members = node.lo..node.lo + node.len;
        if node.len == 1 && !referenced[node.lo] { continue; }
        masks.clear();
        masks.extend(members.clone().map(|v| taken.blocked(v, live, c, &loc, &mut near)));
        let top = limit.saturating_sub(node.len);
        let mut low = 0usize;
        for &k in &anchors_in[n] {
            let j = wins[k].anchor - node.lo;
            if let Some(place) = highest(&taken.surviving(wins[k].at, live, c, &loc)) { low = low.max((place + 1).saturating_sub(j)); }
        }
        let mut high = top;
        for (j, v) in members.clone().enumerate() {
            for at in survived(v, &anchored_at) {
                if let Some(Loc::Reg(a)) = window(at).map(|win| loc[win.anchor]) { high = high.min((a as usize).saturating_sub(1 + j)); }
            }
        }
        let fits = |base: usize| masks.iter().enumerate().all(|(j, mask)| !blocked(mask, base + j));
        let preferred = (node.len == 1).then(|| {
            let places = c.pairs[node.lo].iter().filter_map(|&(_, other)| match loc[other as usize] { Loc::Reg(c) => Some((other, c as usize)), _ => None });
            places.filter(|&(_, c)| (low..=high).contains(&c) && fits(c)).min().map(|(_, c)| c)
        }).flatten();
        let found = preferred.or_else(|| (low..=high.min(top)).find(|&base| fits(base)));
        match found {
            Some(base) => {
                for (j, v) in members.enumerate() {
                    loc[v] = Loc::Reg((base + j) as u8);
                    taken.take(v, (base + j) as u8, live, c);
                }
                for &k in &anchors_in[n] { anchored_at[(wins[k].at + 1) / 64] |= 1 << ((wins[k].at + 1) % 64); }
            }
            None if node.len == 1 && spill && !pinned(node.lo) => {
                loc[node.lo] = Loc::Wide(256 + slots as u16);
                slots += 1;
            }
            None => {
                if (0..=top).any(|base| fits(base)) {
                    let mut bad: Vec<usize> = anchors_in[n].iter().map(|&k| wins[k].at).collect();
                    bad.extend(members.flat_map(|v| survived(v, &open)));
                    stuck.extend(to_move(bad, &|r| anchors_in[n].iter().any(|&k| live.survives(wins[k].at, r))));
                    if w.f.code.len() >= LARGE { continue; }
                }
                if !stuck.is_empty() { break; }
                return Err(Failure::Exhausted(format!(
                    "{name}: more than {limit} registers are alive at once{}", if spill { " across calls" } else { "" })));
            }
        }
    }

    if !stuck.is_empty() {
        stuck.sort_unstable();
        stuck.dedup();
        return Err(Failure::Windows(stuck));
    }
    let mut bad = vec![];
    for (k, win) in wins.iter().enumerate() {
        let Loc::Reg(a) = loc[win.anchor] else { continue };
        let inside = win.members.iter().any(|&m| live.survives(win.at, m));
        if inside || highest(&taken.surviving(win.at, live, c, &loc)).is_some_and(|place| place >= usize::from(a)) { bad.push(k); }
    }
    if !bad.is_empty() {
        let above = |r: Reg| bad.iter().any(|&k: &usize| match (loc[wins[k].anchor], loc[r]) {
            (Loc::Reg(a), Loc::Reg(c)) => c >= a && live.survives(wins[k].at, r),
            _ => false,
        });
        return Err(Failure::Windows(to_move(bad.iter().map(|&k| wins[k].at).collect(), &above)));
    }

    let used = loc.iter().filter_map(|l| match l { Loc::Reg(c) => Some(*c as usize + 1), _ => None }).max().unwrap_or(0);
    Ok(Assignment { loc, used, wide: if slots == 0 { 0 } else { 256 + slots }, raise, taken })
}
