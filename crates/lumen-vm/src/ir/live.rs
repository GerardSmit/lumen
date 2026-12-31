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
    // The register that the exception fills at each handler. What it held before is not read there.
    let mut filled: BTreeMap<usize, Option<Reg>> = BTreeMap::new();
    let enters = f.code.iter().filter_map(|i| match i.op { Op::Enter { handler, value, .. } => Some((handler, value)), _ => None });
    for (at, value) in enters.chain(f.frame_handler.iter().map(|h| (h.at, h.value))) {
        filled.entry(at).and_modify(|v| if *v != Some(value) { *v = None; }).or_insert(Some(value));
    }
    let merge = |row: &mut [u64], live: &[u64], at: usize| {
        for (w, from) in row.iter_mut().zip(&live[at * words..(at + 1) * words]) { *w |= from; }
    };
    // Only what an instruction that comes earlier or is the same continues at can change what others read.
    let mut back = vec![false; n];
    for pc in 0..n {
        for to in f.code[pc].op.target().into_iter().chain(pads[pc].iter().copied()) { if to <= pc { back[to] = true; } }
    }
    loop {
        let mut changed = false;
        for pc in (0..n).rev() {
            let op = &f.code[pc].op;
            row.fill(0);
            for s in successors(pc, op) { if s < n { merge(&mut row, &live, s); } }
            // The exception arrives where the handler starts.
            if !matches!(op, Op::Enter { .. }) { op.visit(&mut |w, written| if written { row[w / 64] &= !(1 << (w % 64)) }); }
            op.visit(&mut |r, written| if !written { row[r / 64] |= 1 << (r % 64) });
            for &h in &pads[pc] {
                let value = filled.get(&h).copied().flatten();
                let read = value.is_some_and(|v| bit(&row, v));
                merge(&mut row, &live, h);
                if let Some(v) = value.filter(|_| !read) { row[v / 64] &= !(1 << (v % 64)); }
            }
            let slot = &mut live[pc * words..(pc + 1) * words];
            if slot[..] != row[..] {
                slot.copy_from_slice(&row);
                changed |= back[pc];
            }
        }
        if !changed { return live; }
    }
}

/// The instructions control can get to other than from the one before: targets of jumps and handlers.
pub(crate) fn entered(f: &Function) -> BTreeSet<usize> {
    let mut all: BTreeSet<usize> = f.frame_handler.iter().map(|h| h.at).collect();
    for i in &f.code {
        all.extend(i.op.target());
        if let Op::Enter { handler, .. } = i.op { all.insert(handler); }
    }
    all
}

/// The handlers that guard each operation.
pub(crate) fn pads(f: &Function, flow: &Flow) -> Vec<Vec<usize>> {
    let mut pads: Vec<Vec<usize>> = vec![Vec::new(); f.code.len()];
    if flow.plain() { return pads; }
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

/// The registers that something can have written before an instruction. All others still hold NIL there, as every
/// register but the arguments does when a function starts.
pub struct Touched { words: usize, rows: Vec<u64> }

impl Touched {
    pub fn of(f: &Function) -> Self {
        let none = Self { words: 0, rows: Vec::new() };
        let (n, words) = (f.code.len(), f.regs.div_ceil(64).max(1));
        if n == 0 || n.saturating_mul(words) > MAX_WORDS || f.frame_handler.is_some() { return none; }
        let Ok(flow) = Flow::of(f) else { return none };
        let pads = pads(f, &flow);
        let (mut rows, mut reached, mut row) = (vec![0u64; n * words], vec![false; n], vec![0u64; words]);
        for r in 0..inputs(f) { rows[r / 64] |= 1 << (r % 64); }
        reached[0] = true;
        loop {
            let mut changed = false;
            for pc in 0..n {
                if !reached[pc] { continue; }
                row.copy_from_slice(&rows[pc * words..(pc + 1) * words]);
                let op = &f.code[pc].op;
                op.visit(&mut |r, written| if written { row[r / 64] |= 1 << (r % 64) });
                for to in successors(pc, op).filter(|&to| to < n).chain(pads[pc].iter().copied()) {
                    changed |= !std::mem::replace(&mut reached[to], true);
                    for (w, from) in rows[to * words..(to + 1) * words].iter_mut().zip(&row) {
                        changed |= from & !*w != 0;
                        *w |= from;
                    }
                }
            }
            if !changed { return Self { words, rows }; }
        }
    }

    /// None when that is not known.
    pub fn before(&self, pc: usize) -> Option<Vec<Reg>> {
        let row = self.rows.get(pc * self.words..(pc + 1) * self.words).filter(|row| !row.is_empty())?;
        Some((0..row.len() * 64).filter(|&r| bit(row, r)).collect())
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
    /// By first instruction.
    loops: BTreeMap<usize, Loop>,
}

#[derive(Clone)]
struct Loop {
    last: usize,
    /// The instructions control enters it at from outside.
    entries: BTreeSet<usize>,
    /// The registers released on the way in.
    regs: Vec<Reg>,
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
        // The way back to an outer loop can come before the body of an inner one, which is part of both.
        let mut loops = BTreeMap::new();
        for (&head, &back) in &heads {
            let mut last = back;
            for (&inner, &end) in heads.range(head..) {
                if inner > last { break; }
                last = last.max(end);
            }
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
            loops.insert(head, Loop { last, entries: at, regs });
        }
        Self { plain, loops }
    }

    /// Whether `r` never holds a reference in the function.
    pub fn plain(&self, r: Reg) -> bool { r / 64 < self.plain.len() && bit(&self.plain, r) }

    /// Whether `r` holds no reference at `pc`, once the loops it is in were entered as they ask.
    pub fn at(&self, pc: usize, r: Reg) -> bool {
        self.plain(r) || self.loops.range(..=pc).any(|(_, l)| pc <= l.last && l.regs.contains(&r))
    }

    /// Where control at `pc` enters loops that release registers from `from` outside them: what to release, in order.
    pub fn entering(&self, from: usize, pc: usize) -> Option<Vec<Reg>> {
        let regs: BTreeSet<Reg> = self.loops.range(..=pc)
            .filter(|(&head, l)| l.entries.contains(&pc) && !(head..=l.last).contains(&from))
            .flat_map(|(_, l)| l.regs.iter().copied()).collect();
        (!regs.is_empty()).then(|| regs.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Const};

    #[test]
    fn what_no_way_to_an_instruction_wrote_is_untouched() {
        let mut b = Builder::new("f", 1);
        let (x, y, error, z) = (b.reg(), b.reg(), b.reg(), b.reg());
        let (more, handler) = (b.label(), b.label());
        b.constant(x, Const::Num(1.0));
        b.branch(0, true, more);
        b.ret([x]);
        b.bind(more);
        b.enter(handler, error);
        b.constant(y, Const::Num(2.0));
        b.emit(Op::Leave);
        b.constant(z, Const::Num(2.0));
        b.ret([y]);
        b.bind(handler);
        b.ret([error]);
        let f = b.finish().unwrap();
        let touched = Touched::of(&f);
        let returns: Vec<_> = (0..f.code.len()).filter(|&pc| matches!(f.code[pc].op, Op::Return { .. })).map(|pc| touched.before(pc).unwrap()).collect();
        assert_eq!(returns[..2], [vec![0, x], vec![0, x, y, error, z]]);
        // The exception can come before or behind the store.
        assert!([0, x, y, error].iter().all(|r| returns[2].contains(r)));
    }

    #[test]
    fn what_a_loop_writes_is_touched_from_its_start_on() {
        let mut b = Builder::new("f", 1);
        let x = b.reg();
        let head = b.label();
        b.bind(head);
        b.emit(Op::Nop);
        b.constant(x, Const::Num(1.0));
        b.branch(0, true, head);
        b.ret([0]);
        let touched = Touched::of(&b.finish().unwrap());
        assert_eq!((touched.before(0), touched.before(9)), (Some(vec![0, x]), None));
    }

    #[test]
    fn a_handler_does_not_read_what_the_exception_replaces() {
        let mut b = Builder::new("f", 1);
        let (x, y) = (b.reg(), b.reg());
        let handler = b.label();
        b.constant(x, Const::Num(1.0));
        b.constant(y, Const::Num(2.0));
        b.enter(handler, x);
        b.call(0, 0, [0]);
        b.emit(Op::Leave);
        b.ret([0]);
        b.bind(handler);
        b.ret([x, y]);
        let f = b.finish().unwrap();
        let live = liveness(&f, &pads(&f, &Flow::of(&f).unwrap()), 1);
        // Before the call the handler still needs `y`, and `x` only after the exception.
        assert_eq!((bit(&live[3..4], x), bit(&live[3..4], y)), (false, true));
        assert!(bit(&live[f.code.len() - 1..], x));
    }
}
