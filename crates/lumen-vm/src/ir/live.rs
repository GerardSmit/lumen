//! Which registers a function still reads: the liveness the passes and every output share.
use super::{infer::Types, successors, Flow, Function, Op, Reg};
use std::collections::{BTreeMap, BTreeSet};

/// Largest liveness table, in words.
pub(crate) const MAX_WORDS: usize = 4_000_000;

/// Registers populated by the caller. A collected keyword map, when supplied,
/// occupies the first slot after the declared parameters.
pub(crate) fn inputs(f: &Function) -> usize {
    f.params.saturating_add(usize::from(f.traits.collects_named)).min(f.regs)
}

pub(super) fn bit(row: &[u64], r: Reg) -> bool { row[r / 64] >> (r % 64) & 1 != 0 }

/// The registers some path reads before writing them, at the start of every instruction. A
/// handler is reached from anywhere it guards, with the registers as they were before.
pub(super) fn liveness(f: &Function, pads: &[Vec<usize>], words: usize) -> Vec<u64> {
    let n = f.code.len();
    let mut live = vec![0u64; n * words];
    let mut row = vec![0u64; words];
    let merge = |row: &mut [u64], live: &[u64], at: usize| {
        for (w, from) in row.iter_mut().zip(&live[at * words..(at + 1) * words]) { *w |= from; }
    };
    loop {
        let mut changed = false;
        for pc in (0..n).rev() {
            let op = &f.code[pc].op;
            row.fill(0);
            for s in successors(pc, op) { if s < n { merge(&mut row, &live, s); } }
            // The exception arrives where the handler starts.
            if !matches!(op, Op::Enter { .. }) { op.visit(&mut |w, written| if written { row[w / 64] &= !(1 << (w % 64)) }); }
            op.visit(&mut |r, written| if !written { row[r / 64] |= 1 << (r % 64) });
            for &h in &pads[pc] { merge(&mut row, &live, h); }
            let slot = &mut live[pc * words..(pc + 1) * words];
            if slot[..] != row[..] {
                slot.copy_from_slice(&row);
                changed = true;
            }
        }
        if !changed { return live; }
    }
}

/// Which instructions only write registers that nothing reads, of those that are `idle` and not kept
/// for what else they do. What only another one of them reads counts as unread.
pub(super) fn unread(f: &Function, pads: &[Vec<usize>], idle: &[bool]) -> Vec<bool> {
    let (n, words) = (f.code.len(), f.regs.div_ceil(64).max(1));
    let mut leader = vec![false; n + 1];
    leader[0] = true;
    for (at, i) in f.code.iter().enumerate() {
        if let Some(to) = i.op.target() {
            leader[to] = true;
            leader[at + 1] = true;
        }
        if i.op.ends() { leader[at + 1] = true; }
        for &h in &pads[at] { leader[h] = true; }
        if at > 0 && pads[at] != pads[at - 1] { leader[at] = true; }
    }
    let starts: Vec<usize> = (0..n).filter(|&at| leader[at]).collect();
    let mut block = vec![0; n];
    for (b, &s) in starts.iter().enumerate() { block[s] = b; }
    // The registers some path reads before writing them, at the start of every block.
    let mut live = vec![0u64; starts.len() * words];
    let mut row = vec![0u64; words];
    let mut unread = vec![false; n];
    // The step at which the set of a block last grew, and the one that last went through the block.
    let (mut grew, mut seen, mut step) = (vec![1usize; starts.len()], vec![0usize; starts.len()], 1);
    let mut again = true;
    while again {
        again = false;
        for b in (0..starts.len()).rev() {
            let (start, end) = (starts[b], starts.get(b + 1).copied().unwrap_or(n));
            let after = || successors(end - 1, &f.code[end - 1].op).filter(|&s| s < n);
            if !after().chain(pads[start].iter().copied()).any(|s| grew[block[s]] > seen[b]) && seen[b] != 0 { continue; }
            step += 1;
            seen[b] = step;
            let merge = |row: &mut [u64], live: &[u64], at: usize| {
                for (w, from) in row.iter_mut().zip(&live[block[at] * words..]) { *w |= from; }
            };
            row.fill(0);
            for s in after() { merge(&mut row, &live, s); }
            for at in (start..end).rev() {
                let op = &f.code[at].op;
                // The exception arrives where the handler starts.
                let writes = !matches!(op, Op::Enter { .. });
                unread[at] = idle[at] && writes && {
                    let (mut some, mut wanted) = (false, false);
                    op.visit(&mut |r, written| if written {
                        some = true;
                        wanted |= row[r / 64] >> (r % 64) & 1 != 0;
                    });
                    some && !wanted
                };
                if !unread[at] {
                    if writes { op.visit(&mut |w, written| if written { row[w / 64] &= !(1 << (w % 64)) }); }
                    op.visit(&mut |r, written| if !written { row[r / 64] |= 1 << (r % 64) });
                }
                for &h in &pads[at] { merge(&mut row, &live, h); }
            }
            let slot = &mut live[b * words..(b + 1) * words];
            if slot[..] != row[..] {
                slot.copy_from_slice(&row);
                step += 1;
                grew[b] = step;
                again = true;
            }
        }
    }
    unread
}

/// The handlers that guard each operation.
pub(crate) fn pads(f: &Function, flow: &Flow) -> Vec<Vec<usize>> {
    let mut pads: Vec<Vec<usize>> = vec![Vec::new(); f.code.len()];
    for &((state, pc), out) in &flow.nodes {
        for h in flow.handlers(state).iter().chain(flow.handlers(out)) {
            if !pads[pc].contains(&h.at) { pads[pc].push(h.at); }
        }
    }
    pads
}

/// The registers whose value no path reads after an instruction, so that an output may hand it
/// on instead of copying it. Parameters and the registers a debugger shows by name are always read.
pub struct Ends {
    words: usize,
    /// Per instruction, the registers read after it.
    after: Vec<u64>,
    /// Per instruction, the registers read from its start on.
    before: Vec<u64>,
}

impl Ends {
    pub fn of(f: &Function) -> Self {
        let none = Self { words: 0, after: Vec::new(), before: Vec::new() };
        let (n, words) = (f.code.len(), f.regs.div_ceil(64).max(1));
        if n == 0 || n.saturating_mul(words) > MAX_WORDS { return none; }
        let Ok(flow) = Flow::of(f) else { return none };
        let pads = pads(f, &flow);
        let mut live = liveness(f, &pads, words);
        let mut after = vec![0u64; n * words];
        for pc in 0..n {
            let row = &mut after[pc * words..(pc + 1) * words];
            for at in successors(pc, &f.code[pc].op).filter(|&s| s < n).chain(pads[pc].iter().copied()) {
                for (w, from) in row.iter_mut().zip(&live[at * words..(at + 1) * words]) { *w |= from; }
            }
            for r in f.locals.iter().map(|l| l.reg).chain(0..inputs(f)) { row[r / 64] |= 1 << (r % 64); }
        }
        for (pc, row) in live.chunks_mut(words).enumerate() {
            let shown = f.locals.iter().filter(|l| (l.from..l.to).contains(&pc)).map(|l| l.reg);
            for r in shown.chain(0..inputs(f)) { row[r / 64] |= 1 << (r % 64); }
        }
        Self { words, after, before: live }
    }

    /// Whether no path reads the value `r` holds when the instruction at `pc` starts, and the
    /// register is no parameter and no local a debugger shows by name there.
    pub fn free_at(&self, pc: usize, r: Reg) -> bool {
        let Some(row) = self.before.get(pc * self.words..(pc + 1) * self.words) else { return false };
        row.get(r / 64).is_some_and(|w| w >> (r % 64) & 1 == 0)
    }

    /// Whether no path reads the value `r` holds after the instruction at `pc`.
    pub fn ends(&self, pc: usize, r: Reg) -> bool {
        let Some(row) = self.after.get(pc * self.words..(pc + 1) * self.words) else { return false };
        row.get(r / 64).is_some_and(|w| w >> (r % 64) & 1 == 0)
    }
}

/// The registers that hold no reference at an instruction: those the analysis proved never hold one
/// ([`Types::plain`]), and inside a loop the registers released where control enters it. Those are
/// registers the loop only stores nil, bools and numbers in, whose value no path reads where control
/// enters the loop and which are no parameter or named local there. An output that releases them on
/// every way into the loop needs no release of what they held inside it. A loop that a handler
/// starts inside of has none.
#[derive(Clone, Default)]
pub struct Clean {
    plain: Vec<u64>,
    /// By first instruction: the last one, and the registers released on the way in.
    loops: BTreeMap<usize, (usize, Vec<Reg>)>,
    /// The instructions control enters such a loop at from outside it, with the loop's first one.
    entries: BTreeMap<usize, usize>,
}

impl Clean {
    pub fn of(f: &Function, types: &Types, ends: &Ends) -> Self {
        let mut plain = vec![0u64; f.regs.div_ceil(64)];
        for r in (0..f.regs).filter(|&r| types.plain(r)) { plain[r / 64] |= 1 << (r % 64); }
        let code = &f.code;
        let mut heads: BTreeMap<usize, usize> = BTreeMap::new();
        for (pc, i) in code.iter().enumerate() {
            if let Some(to) = i.op.target().filter(|&to| to <= pc) {
                let last = heads.entry(to).or_insert(pc);
                *last = (*last).max(pc);
            }
        }
        let (mut loops, mut entries) = (BTreeMap::new(), BTreeMap::new());
        for (head, last) in heads {
            let inside = |pc: usize| (head..=last).contains(&pc);
            if f.frame_handler.is_some_and(|h| inside(h.at)) { continue; }
            let mut at = BTreeSet::from([head]);
            let mut handled = false;
            for (_, i) in code.iter().enumerate().filter(|(pc, _)| !inside(*pc)) {
                at.extend(i.op.target().filter(|&to| inside(to)));
                handled |= matches!(i.op, Op::Enter { handler, .. } if inside(handler));
            }
            if handled { continue; }
            let (mut written, mut leaves) = (BTreeSet::new(), BTreeSet::new());
            for (pc, i) in code.iter().enumerate().take(last + 1).skip(head) {
                i.op.visit(&mut |r, w| if w {
                    written.insert(r);
                    if types.leaves_reference(pc, r) { leaves.insert(r); }
                });
            }
            let regs: Vec<Reg> = written.into_iter()
                .filter(|&r| r < f.regs && !leaves.contains(&r) && !bit(&plain, r) && at.iter().all(|&pc| ends.free_at(pc, r)))
                .collect();
            if regs.is_empty() { continue; }
            loops.insert(head, (last, regs));
            entries.extend(at.into_iter().map(|pc| (pc, head)));
        }
        Self { plain, loops, entries }
    }

    /// Whether `r` never holds a reference in the function.
    pub fn plain(&self, r: Reg) -> bool { r / 64 < self.plain.len() && bit(&self.plain, r) }

    /// Whether `r` holds no reference at `pc`, once the loops it is in were entered as they ask.
    pub fn at(&self, pc: usize, r: Reg) -> bool {
        self.plain(r) || self.loops.range(..=pc).any(|(_, (last, regs))| pc <= *last && regs.contains(&r))
    }

    /// Where control at `pc` enters a loop that releases registers from `from` outside it: what to release.
    pub fn entering(&self, from: usize, pc: usize) -> Option<&[Reg]> {
        let head = *self.entries.get(&pc)?;
        let (last, regs) = &self.loops[&head];
        (!(head..=*last).contains(&from)).then_some(regs.as_slice())
    }
}
