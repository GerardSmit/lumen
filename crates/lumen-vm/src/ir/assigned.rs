//! Removes the checks of variables that are set on every path.
//!
//! A variable is unset where it holds the hole that the program start or a deletion put there. A
//! forward analysis over the paths of `ir/flow.rs` follows those holes through copies. The result of
//! an operation counts as a value, whatever it is: assigning it sets the variable.
use super::{successors, Const, Flow, Function, Module, Op, Reg};

/// Largest table, in words.
const MAX_WORDS: usize = 4_000_000;

pub(super) fn module(m: &mut Module) { m.functions.iter_mut().filter(|f| !f.traits.elsewhere).for_each(function); }

fn has(row: &[u64], r: Reg) -> bool { row[r / 64] >> (r % 64) & 1 != 0 }

fn set(row: &mut [u64], r: Reg, unset: bool) {
    let bit = 1 << (r % 64);
    if unset { row[r / 64] |= bit } else { row[r / 64] &= !bit }
}

/// The register that the operation may put a hole in.
pub(super) fn gives_hole(op: &Op) -> Option<Reg> {
    match *op {
        Op::Const { dst, value: Const::Hole } | Op::GetCell { dst, unset: true, .. } | Op::GetStatic { dst, unset: true, .. } | Op::GetCapture { dst, .. }
        | Op::CaptureOf { dst, cell: false, .. } => Some(dst),
        Op::Method { dst, .. } => Some(dst + 1),
        _ => None,
    }
}

/// Which registers can be unset after the instruction, given those before it.
fn apply(op: &Op, row: &mut [u64]) {
    match op {
        Op::Enter { .. } => {}
        Op::CheckSet { src, .. } => set(row, *src, false),
        Op::Copy { dst, src } => { let unset = has(row, *src); set(row, *dst, unset); }
        _ => {
            op.visit(&mut |r, written| if written { set(row, r, false) });
            if let Some(r) = gives_hole(op) { set(row, r, true); }
        }
    }
}

/// The registers that can be unset, by instruction.
pub(super) struct Unset { rows: Vec<u64>, seen: Vec<bool>, words: usize }

impl Unset {
    /// Whether `r` can be before the instruction. True where no path leads.
    pub fn at(&self, at: usize, r: Reg) -> bool { !self.seen[at] || has(&self.rows[at * self.words..(at + 1) * self.words], r) }

    /// None for a function that is too large or not checked.
    pub fn of(f: &Function) -> Option<Self> { unset(f) }
}

fn function(f: &mut Function) {
    if !f.code.iter().any(|i| matches!(i.op, Op::CheckSet { .. })) { return; }
    let Some(unset) = Unset::of(f) else { return };
    for (at, i) in f.code.iter_mut().enumerate() {
        if matches!(i.op, Op::CheckSet { src, .. } if !unset.at(at, src)) { i.op = Op::Nop; }
    }
}

fn unset(f: &Function) -> Option<Unset> {
    let (n, words) = (f.code.len(), f.regs.div_ceil(64).max(1));
    if n.saturating_mul(words) > MAX_WORDS { return None; }
    let flow = Flow::of(f).ok()?;
    let mut pads: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &((state, at), out) in &flow.nodes {
        for h in flow.handlers(state).iter().chain(flow.handlers(out)) {
            if !pads[at].contains(&h.at) { pads[at].push(h.at); }
        }
    }
    let mut unset = vec![0u64; n * words];
    let mut seen = vec![false; n];
    if f.traits.marks_missing { for r in f.required..f.params { set(&mut unset[..words], r, true); } }
    seen[0] = true;
    let mut work = vec![0];
    let (mut before, mut after) = (vec![0u64; words], vec![0u64; words]);
    while let Some(at) = work.pop() {
        let op = &f.code[at].op;
        before.copy_from_slice(&unset[at * words..(at + 1) * words]);
        after.copy_from_slice(&before);
        apply(op, &mut after);
        let mut arrive = |to: usize, row: &[u64], given: Option<Reg>| {
            let mut changed = !std::mem::replace(&mut seen[to], true);
            for (n, (there, from)) in unset[to * words..(to + 1) * words].iter_mut().zip(row).enumerate() {
                let given = given.filter(|r| r / 64 == n).map_or(0, |r| 1 << (r % 64));
                let new = from & !given & !*there;
                *there |= new;
                changed |= new != 0;
            }
            if changed { work.push(to); }
        };
        for to in successors(at, op) {
            let given = match op { Op::BranchGiven { param, to: there } if *there == to => Some(*param), _ => None };
            arrive(to, &after, given);
            // What was tried in vain gave nothing.
            if matches!(op, Op::Attempt { other, .. } | Op::GuardInstance { other, .. } | Op::GetInherited { other, .. } if *other == to) {
                arrive(to, &before, None);
            }
        }
        if let Op::Enter { handler, .. } = op { arrive(*handler, &before, None); }
        // An error leaves the registers as they were before the instruction, or after it.
        for &to in &pads[at] {
            arrive(to, &before, None);
            arrive(to, &after, None);
        }
    }
    Some(Unset { rows: unset, seen, words })
}
