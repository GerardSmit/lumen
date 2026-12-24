//! Keeps values that are copied into a run of consecutive registers, or out of one, in the run.
//!
//! Operands that must be consecutive are copied there from where they were computed, and results are
//! copied from the registers a call leaves them in. Where the register on the other side of such a
//! copy has nothing but that value, for a short while, it becomes the one of the run and the copy goes.
use super::assign::{linked, shares, window};
use super::live::{Lists, Live};
use super::rewrite::{regs_mut, Work};
use crate::ir::{Op, Reg};
use std::collections::BTreeMap;

/// The most instructions such a value is kept for. The registers of a run are placed together, so
/// one that is taken for long leaves the others few places.
const SHORT: u32 = 64;

const NONE: usize = usize::MAX;

/// Where a register has values: see [`Live::kept`], and where it is written.
#[derive(Clone, Default)]
struct Held {
    kept: Vec<(u32, u32)>,
    writes: Vec<u32>,
}

impl Held {
    fn after(&self, at: u32) -> bool { self.kept.iter().any(|&(from, to)| (from..=to).contains(&at)) }

    /// Whether a value of one is overwritten by one of the other.
    fn clashes(&self, other: &Held) -> bool {
        self.writes.iter().any(|&at| other.after(at) || other.writes.contains(&at)) || other.writes.iter().any(|&at| self.after(at))
    }
}

/// Whether anything changed. `live` is of `w` as it is.
pub(super) fn gather(w: &mut Work, live: &Live) -> bool {
    let (n, regs) = (w.f.code.len(), w.f.regs);
    if !w.f.code.iter().any(|i| matches!(i.op, Op::Copy { .. })) { return false; }
    // By register: the first one of its run.
    let link = linked(w);
    let mut run = vec![NONE; regs];
    for r in 0..regs {
        if r > 0 && link[r - 1] { run[r] = run[r - 1]; } else if link[r] { run[r] = r; }
    }
    let mut fixed = vec![false; regs];
    fixed[..w.f.params].fill(true);
    for r in live.entering(0).chain(w.f.locals.iter().map(|l| l.reg)).chain(w.f.frame_handler.map(|h| h.value)) { fixed[r] = true; }
    for h in live.caught.iter().flatten() { fixed[h.value] = true; }
    for &r in w.anchors.values().chain(w.outs.values()).chain(&w.pairs) {
        fixed[r] = true;
        if let Some(next) = fixed.get_mut(r + 1) { *next = true; }
    }
    for i in &w.f.code { if let Op::Enter { value, .. } = i.op { fixed[value] = true; } }

    let writes: Vec<(u32, u32)> = (0..n).flat_map(|at| live.defs[at].iter().map(move |&d| (d as u32, at as u32))).collect();
    let writes = Lists::group(regs, &writes);
    let mut held: BTreeMap<Reg, Held> = BTreeMap::new();
    let mut to: Vec<Reg> = (0..regs).collect();
    let mut keep = vec![true; n];
    let mut names: Vec<(Reg, (usize, usize), Reg)> = vec![];
    for at in 0..n {
        let Op::Copy { dst, src } = w.f.code[at].op else { continue };
        let (d, s) = (to[dst], to[src]);
        let (free, member) = match (run[d] != NONE, run[s] != NONE) {
            (true, false) => (s, d),
            (false, true) => (d, s),
            _ => continue,
        };
        // Only a register that no copy was merged into yet is free.
        if fixed[free] || fixed[member] || writes[free].len() != 1 || held.contains_key(&free) { continue; }
        let one = Held { kept: live.kept[free].to_vec(), writes: writes[free].to_vec() };
        let (first, last) = (one.writes[0], one.kept.iter().map(|k| k.1).max().unwrap_or(0).max(one.writes[0]));
        if one.kept.iter().any(|k| k.0 < first) || last - first > SHORT { continue; }
        let many = held.entry(member).or_insert_with(|| Held { kept: live.kept[member].to_vec(), writes: writes[member].to_vec() });
        let reads = |at: u32, r: Reg| live.uses[at as usize].iter().any(|&u| to[u] == r);
        let both = |at: u32, r: Reg| !shares(&w.f.code[at as usize].op) && reads(at, r);
        let strict = both(first, member) || many.writes.iter().any(|&at| both(at, free));
        // What survives a call sits below its run.
        let above = || (first..=last).any(|at| one.after(at) && window(w, at as usize).is_some_and(|win| run[to[win]] == run[member]));
        if one.clashes(many) || strict || above() {
            if many.writes.len() == writes[member].len() { held.remove(&member); }
            continue;
        }
        many.kept.extend(one.kept);
        many.writes.extend(one.writes);
        if let Some(&source) = w.sources.get(free) { names.push((member, (w.origin[first as usize], w.origin[(last as usize + 1).min(n - 1)]), source)); }
        to[free] = member;
        keep[at] = false;
    }
    if keep.iter().all(|&k| k) { return false; }
    for i in &mut w.f.code { regs_mut(&mut i.op, &mut |r| *r = to[*r]); }
    for (r, range, source) in names { w.names.entry(r).or_default().push((range, source)); }
    w.retain(&keep);
    true
}
