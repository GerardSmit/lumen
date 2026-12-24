//! Branch history is a layout hint, never a proof. Two saturating nibbles
//! share the per-word feedback byte with result kinds. Conditional jumps do
//! not produce results. As for reads, the index is the *last* word, including
//! any auxiliary word. A single observation against the trend cancels a
//! cold hint even if the other counter has already saturated.
//!
//! The byte above them has how many times in a row it went the same way: which way and how often so
//! far (four bits), how often the last time before it changed (three), and whether that was another
//! number than the time before (one).
//!
//! The upper half counts both ways once more, up to 255: the nibbles soon only know of the last few
//! times, which are no measure of all of them where neighbors in a list go the same way.

use std::cell::Cell;

use super::frozen::{Frozen, Text};
use super::{
    analyze, ElemClass, ProtoJit, Sample, ViewKinds, FB_ELEM_GREW, FB_ELEM_NAMED, FB_ELEM_PLAIN, FB_ELEM_TEXT, FB_ELEM_VIEW, FB_KINDS, FB_NUM, FB_OTHER, FB_TAGS,
    FB_STEP_ENTRY, FB_STEP_INDEX, FB_STEP_PAIR,
};
use crate::bytecode::op::ArithOp;
use crate::bytecode::op::CmpOp;
use crate::bytecode::{Insn, Lang, Op};

/// A conditional jump with this sample jumped or fell through.
#[inline(always)]
pub(in crate::bytecode) fn note_branch(cell: &Cell<Sample>, taken: bool) {
    if taken {
        note_way::<4>(cell);
    } else {
        note_way::<0>(cell);
    }
}

/// The most that is told of how often a branch goes the same way in a row.
const RUN: Sample = 7;

/// `old` with the times in a row counted on.
#[inline(always)]
fn run_of_branches(old: Sample, taken: bool) -> Sample {
    let run = old >> 8 & RUN;
    if old >> 11 & 1 == taken as Sample {
        return if run == RUN { old } else { old + (1 << 8) };
    }
    let mut new = old & !0x0f00 | 1 << 8 | (taken as Sample) << 11;
    // Once is what the way out of a loop is taken.
    if run > 1 {
        let same = old >> 12 & RUN == run;
        new = new & !0xf000 | run << 12 | (!same as Sample) << 15;
    }
    new
}

/// Where the long counts of the two ways are.
const LONG: u32 = 16;

/// Runs of a branch that are enough to tell from how it goes.
const ENOUGH: u32 = 32;

/// How often a branch fell through and how often it jumped, by its long counts.
fn both(counts: u16) -> (u32, u32) {
    (u32::from(counts & 0xff), u32::from(counts >> 8))
}

/// The long counts in the sample of a branch, 0 for few.
pub(super) fn enough_counts(sample: Sample) -> u16 {
    let counts = (sample >> LONG) as u16;
    let (fell, jumped) = both(counts);
    if fell + jumped < ENOUGH { 0 } else { counts }
}

/// `old` with half of the long counts. One that is not zero stays so.
#[cold]
fn halved(old: Sample) -> Sample {
    let half = |at: u32| {
        let n = old >> at & 0xff;
        (n - n / 2) << at
    };
    old & 0xffff | half(LONG) | half(LONG + 8)
}

/// A conditional jump with this sample went the way whose count is at bit `AT`.
#[inline(always)]
pub(in crate::bytecode) fn note_way<const AT: u32>(cell: &Cell<Sample>) {
    let mut old = run_of_branches(cell.get(), AT != 0);
    let long = LONG + 2 * AT;
    if old >> long & 0xff == 0xff {
        old = halved(old);
    }
    old += 1 << long;
    cell.set(old);
    if old & 15 << AT != 15 << AT {
        cell.set(old + (1 << AT));
    } else if old & 14 << (4 - AT) != 0 {
        // Both ways taken and this one saturated: halve both, so the counts keep the
        // ratio of the two ways (how many iterations a loop runs per exit). Neither
        // reaches zero, so no edge turns rare.
        cell.set((old & !0xff | old >> 1 & 0x77) + (1 << AT));
    }
}

/// An instruction with this sample produced `v`.
#[inline(always)]
pub(in crate::bytecode) fn note_kind<L: Lang>(cell: &Cell<Sample>, v: &L::Value) {
    let Some(spec) = L::JIT else { return };
    // SAFETY: every value starts with its tag byte (the layout contract).
    let tag = unsafe { *(v as *const L::Value as *const u8) };
    let kind = if tag == spec.num_tag { FB_NUM } else { FB_OTHER };
    cell.set(cell.get() | kind | 1 << (FB_TAGS + u32::from(tag)).min(Sample::BITS - 1));
}

/// An element access with this sample had a container of `class`.
#[inline(always)]
pub(in crate::bytecode) fn note_elem(cell: &Cell<Sample>, class: ElemClass) {
    let old = cell.get();
    let new = match class {
        ElemClass::View(k) => {
            let seen = if old & FB_ELEM_VIEW != 0 { old } else { old & !(0xffff << FB_KINDS) };
            seen | FB_ELEM_VIEW | Sample::from(ViewKinds::bit(k)) << FB_KINDS
        }
        ElemClass::Text if old & FB_ELEM_VIEW == 0 => old | FB_ELEM_TEXT,
        _ => old | FB_ELEM_PLAIN,
    };
    if new != old {
        cell.set(new);
    }
}

/// A step of a loop with this sample went on to `position`.
#[inline(always)]
pub(in crate::bytecode) fn note_step<L: Lang>(cell: &Cell<Sample>, position: &L::Value) {
    let (Some(seq), Some(at)) = (L::JIT_SEQUENCE, L::num(position)) else { return };
    let how = match at {
        at if at >= 0.0 => FB_STEP_INDEX,
        at if (seq.pairs)(at) => FB_STEP_PAIR,
        _ => FB_STEP_ENTRY,
    };
    cell.set(cell.get() | how);
}

/// The key of an element access with this sample is no number.
#[inline(always)]
pub(in crate::bytecode) fn note_named(cell: &Cell<Sample>) {
    if cell.get() & FB_ELEM_VIEW == 0 {
        cell.set(cell.get() | FB_ELEM_NAMED);
    }
}

/// A field read with this sample found a view.
#[inline(always)]
pub(in crate::bytecode) fn note_view(cell: &Cell<Sample>) {
    cell.set(cell.get() | FB_ELEM_VIEW);
}

/// An element read with this sample found `v` under a number in a container that is no view.
#[inline(always)]
pub(in crate::bytecode) fn note_plain<L: Lang>(cell: &Cell<Sample>, v: &L::Value) {
    if L::JIT_ELEM.is_some() {
        cell.set(cell.get() | FB_ELEM_PLAIN);
    }
    if L::KIND_FEEDBACK {
        note_kind::<L>(cell, v);
    }
}

/// What an element access with this sample goes by.
#[inline(always)]
pub(in crate::bytecode) fn note_access<L: Lang>(cell: &Cell<Sample>, lang: &mut L, list: &L::Value, key: &L::Value) {
    if L::JIT_ELEM.is_some() {
        note_elem(cell, lang.jit_elem_class(list));
        if L::num(key).is_none() {
            note_named(cell);
        }
    }
}

impl Samples for ProtoJit {
    #[inline(always)]
    fn feedback(&self, last: usize) -> Sample {
        self.fb.get().and_then(|v| v.get(last)).map_or(0, Cell::get)
    }
}

impl ProtoJit {
    /// The samples of the words of the function, one each.
    #[inline(always)]
    pub(in crate::bytecode) fn samples(&self) -> *const Cell<Sample> {
        self.fb.get_or_init(|| vec![Cell::new(0); self.words as usize].into()).as_ptr()
    }

    #[inline(always)]
    pub(in crate::bytecode) fn note_step<L: Lang>(&self, last: usize, position: &L::Value) {
        if let Some(cell) = self.feedback_cell(last) {
            note_step::<L>(cell, position);
        }
    }

    #[inline(always)]
    pub(in crate::bytecode) fn note_branch(&self, last: usize, taken: bool) {
        if let Some(cell) = self.feedback_cell(last) {
            note_branch(cell, taken);
        }
    }
}

/// The feedback of a function.
pub(super) trait Samples {
    /// Of the instruction whose last word is at `last`.
    fn feedback(&self, last: usize) -> Sample;

    /// Whether the element access ending at `last` had keys that are no numbers.
    fn elem_named(&self, last: usize) -> bool {
        self.feedback(last) & (FB_ELEM_VIEW | FB_ELEM_NAMED) == FB_ELEM_NAMED
    }

    /// Whether the element read ending at `last` saw texts and nothing else.
    fn elem_text(&self, last: usize) -> bool {
        self.feedback(last) & (FB_ELEM_VIEW | FB_ELEM_PLAIN | FB_ELEM_TEXT) == FB_ELEM_TEXT
    }

    /// Whether the steps of the loop at `last` were all over entries, and whether those made pairs.
    fn steps_entries(&self, last: usize) -> Option<bool> {
        match self.feedback(last) {
            FB_STEP_ENTRY => Some(false),
            FB_STEP_PAIR => Some(true),
            _ => None,
        }
    }

    /// Whether the element store ending at `last` added elements to lists and saw nothing else.
    fn elem_grew(&self, last: usize) -> bool {
        self.feedback(last) & (FB_ELEM_VIEW | FB_ELEM_GREW) == FB_ELEM_GREW
    }

    /// Whether the element read ending at `last` gave something else than a number.
    fn elem_other(&self, last: usize) -> bool {
        self.feedback(last) & FB_OTHER != 0
    }

    /// The tags of what the instruction ending at `last` gave, if all are known.
    fn tags_given(&self, last: usize) -> Option<u32> {
        let tags = self.feedback(last) >> FB_TAGS;
        (tags != 0 && tags >> (Sample::BITS - 1 - FB_TAGS) == 0).then_some(tags)
    }

    /// Whether the access ending at `last` saw a view.
    fn saw_view(&self, last: usize) -> bool {
        self.feedback(last) & FB_ELEM_VIEW != 0
    }

    /// The containers an element access ending at `last` saw: whether ordinary (or other) ones,
    /// and views with their kinds.
    fn elem_seen(&self, last: usize) -> (bool, Option<ViewKinds>) {
        let f = self.feedback(last);
        (f & FB_ELEM_PLAIN != 0, (f & FB_ELEM_VIEW != 0).then(|| ViewKinds::of((f >> FB_KINDS) as u16)))
    }

    /// How often the conditional jump `insn` at `pc` fell through and how often it jumped,
    /// relative to each other (counts saturate at 15).
    fn branch_counts(&self, pc: usize, insn: Insn) -> (u8, u8) {
        let counts = self.feedback(pc + insn.len as usize - 1);
        (counts as u8 & 15, counts as u8 >> 4)
    }

    /// The long counts of the branch ending at `last` from before there was native code (0: few).
    fn first(&self, _last: usize) -> u16 {
        0
    }

    /// How often the conditional jump `insn` at `pc` fell through and how often it jumped, relative
    /// to each other, as long as the interpreter ran all of the function.
    fn odds(&self, pc: usize, insn: Insn) -> (u32, u32) {
        let last = pc + insn.len as usize - 1;
        let (now, first) = (both((self.feedback(last) >> LONG) as u16), self.first(last));
        if first == 0 {
            return now;
        }
        // A way first taken later is one that is taken.
        let (fell, jumped) = both(first);
        (fell.max(now.0.min(1)), jumped.max(now.1.min(1)))
    }

    /// How often in a row the conditional jump `insn` at `pc` went the same way before it went the
    /// other way once, when that was as often the last two times, and not many.
    fn steady_run(&self, pc: usize, insn: Insn) -> Option<u8> {
        let sample = self.feedback(pc + insn.len as usize - 1);
        let run = sample >> 12 & RUN;
        (sample >> 15 == 0 && run != 0 && run != RUN).then_some(run as u8)
    }

    /// The share of the runs of the conditional jump `insn` at `pc` that jumped; `None` for
    /// another instruction and one that never ran.
    fn jumped(&self, pc: usize, insn: Insn) -> Option<f32> {
        let (fell, jumped) = self.odds(pc, insn);
        (counted(insn) && fell + jumped != 0).then(|| jumped as f32 / (fell + jumped) as f32)
    }

    /// Of sixteen runs of the conditional jump `insn` at `pc`, how many jumped, when some did and
    /// some did not.
    fn share(&self, pc: usize, insn: Insn) -> Option<u8> {
        let (fell, jumped) = self.odds(pc, insn);
        let all = fell + jumped;
        (counted(insn) && fell != 0 && jumped != 0).then(|| ((jumped * 16 + all / 2) / all).clamp(1, 15) as u8)
    }

    /// Whether the conditional jumps among `insns` say that none of them ran.
    fn idle(&self, insns: &[(usize, Insn)]) -> bool {
        let mut jumps = insns.iter().filter(|(_, i)| counted(*i)).peekable();
        jumps.peek().is_some() && jumps.all(|&(pc, i)| self.branch_counts(pc, i) == (0, 0))
    }

    /// The unobserved successor after at least fifteen identical outcomes.
    /// No other opcodes interpret their feedback as a branch count.
    fn rare_edge(&self, pc: usize, insn: Insn) -> Option<usize> {
        let next = pc + insn.len as usize;
        let counts = self.feedback(next - 1) & 0xff;
        if !matches!(counts, 0x0f | 0xf0) || !counted(insn) {
            return None;
        }
        let target = insn.target(pc)?;
        (next != target).then_some(if counts == 0xf0 { next } else { target })
    }
}

/// Instructions of a way never taken that are looked at, and of the other one.
const NEAR: usize = 8;
const AROUND: usize = 64;

impl<L: Lang> Frozen<L> {
    /// The [`Samples::rare_edge`] of the conditional jump `insn` at `pc` that is worth a guard:
    /// one that is not back on the other way, or at the end of the loop or the function, after a
    /// few instructions that need no feedback.
    pub(super) fn rare_way(&self, pc: usize, insn: Insn) -> Option<usize> {
        let rare = self.jit.rare_edge(pc, insn)?;
        let after = |at: usize, i: Insn| analyze::flow(self, at, &i).0;
        let mut around = Vec::with_capacity(AROUND);
        let mut work: Vec<usize> = after(pc, insn).into_iter().filter(|&t| t != rare).collect();
        while let Some(at) = work.pop().filter(|_| around.len() < AROUND) {
            if around.contains(&at) {
                continue;
            }
            around.push(at);
            if let Some(i) = self.insn(at).filter(|i| i.op() != Some(Op::JumpBack)) {
                let rare = self.jit.rare_edge(at, i);
                work.extend(after(at, i).into_iter().filter(|&t| rare != Some(t)));
            }
        }
        let mut near = Vec::with_capacity(NEAR);
        work.clear();
        work.push(rare);
        while let Some(at) = work.pop() {
            if around.contains(&at) || near.contains(&at) {
                continue;
            }
            let Some(i) = self.insn(at).filter(|i| near.len() < NEAR && i.op().is_some_and(plain)) else {
                return Some(rare);
            };
            near.push(at);
            if !matches!(i.op(), Some(Op::JumpBack | Op::Return)) {
                work.extend(after(at, i));
            }
        }
        None
    }
}

/// Whether `op` compiles to the same without feedback.
fn plain(op: Op) -> bool {
    ArithOp::of(op).is_some()
        || CmpOp::of(op).is_some()
        || matches!(
            op,
            Op::Nop
                | Op::Move
                | Op::LoadNil
                | Op::LoadBool
                | Op::LoadInt
                | Op::LoadK
                | Op::LoadKX
                | Op::GetUpval
                | Op::GetUpvalCell
                | Op::GetCell
                | Op::Not
                | Op::Neg
                | Op::Jump
                | Op::JumpX
                | Op::JumpBack
                | Op::JumpIf
                | Op::JumpIfNot
                | Op::JumpIfNil
                | Op::JumpIfEq
                | Op::JumpIfNe
                | Op::JumpIfLt
                | Op::JumpIfLe
                | Op::JumpIfGt
                | Op::JumpIfGe
                | Op::Return
        )
}

/// Whether the feedback of `insn` counts its branches.
fn counted(insn: Insn) -> bool {
    matches!(
        insn.op(),
        Some(
            Op::JumpIf
                | Op::JumpIfNot
                | Op::JumpIfNil
                | Op::JumpIfEq
                | Op::JumpIfNe
                | Op::JumpIfLt
                | Op::JumpIfLe
                | Op::JumpIfGt
                | Op::JumpIfGe
        )
    )
}

/// Tag only exclusive successors. A join, a loop entry or a block with no
/// samples keeps the static layout. The backend propagates the tag to blocks
/// dominated by that successor.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Incoming {
    #[default]
    None,
    Rare,
    /// So many of sixteen runs of the branch go here.
    Of(u8),
    Normal,
}

impl Incoming {
    pub(super) fn observe(
        dest: &mut [Self],
        jit: &impl Samples,
        pc: usize,
        insn: Insn,
        at: &[u32],
        succ: &[usize],
    ) {
        let (rare, share) = if succ.len() == 2 {
            (jit.rare_edge(pc, insn), jit.share(pc, insn).zip(insn.target(pc)))
        } else {
            (None, None)
        };
        for &s in succ {
            let entry = &mut dest[at[s] as usize];
            *entry = match share {
                _ if *entry != Self::None => Self::Normal,
                _ if rare == Some(s) => Self::Rare,
                Some((jumped, target)) => Self::Of(if s == target { jumped } else { 16 - jumped }),
                None => Self::Normal,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::insn::ad;

    fn branch(op: Op, len: u8, d: i16) -> Insn {
        Insn {
            word: ad(op as u8, 0, d),
            aux: 0,
            aux2: 0,
            len,
        }
    }

    #[test]
    fn translating_without_samples_keeps_the_table_unallocated() {
        let jit = ProtoJit::new(1024);
        let cmp = branch(Op::JumpIfLt, 2, 1);
        assert_eq!(jit.feedback(1), 0);
        assert_eq!(jit.rare_edge(0, cmp), None);
        assert!(jit.fb.get().is_none());
        jit.note_branch(1, true);
        let cells = jit.fb.get().unwrap();
        assert_eq!(cells.len(), 1024);
        assert_eq!(jit.feedback(1), 16);
        jit.note_branch(2, false);
        assert_eq!(cells[2].get(), 1);
    }

    #[test]
    fn counts_are_independent_saturating_and_use_the_last_word() {
        let cmp = branch(Op::JumpIfLt, 2, 1);
        for taken in [true, false] {
            let jit = ProtoJit::new(4);
            for _ in 0..15 {
                assert_eq!(jit.rare_edge(0, cmp), None);
                jit.note_branch(1, taken);
            }
            for _ in 0..300 {
                jit.note_branch(1, taken);
            }
            assert_eq!(jit.rare_edge(0, cmp), Some(if taken { 2 } else { 3 }));
            assert_eq!(jit.rare_edge(0, branch(Op::JumpIfNot, 1, 1)), None);
            assert_eq!(jit.rare_edge(0, branch(Op::JumpIfGe, 2, 0)), None);
            jit.note_branch(1, !taken);
            assert_eq!(jit.rare_edge(0, cmp), None);
            for _ in 0..300 {
                jit.note_branch(1, !taken);
            }
            assert_eq!(jit.feedback(1), 255);
        }
    }

    #[test]
    fn a_join_is_never_cold_from_just_one_predecessor() {
        let jit = ProtoJit::new(4);
        for _ in 0..15 {
            jit.note_branch(0, false);
        }
        let at = [0, 1, 2, 3];
        let mut dest = [Incoming::None; 4];
        Incoming::observe(
            &mut dest,
            &jit,
            0,
            branch(Op::JumpIfNot, 1, 2),
            &at,
            &[1, 3],
        );
        assert!(dest[1] == Incoming::Normal && dest[3] == Incoming::Rare);
        Incoming::observe(&mut dest, &jit, 2, branch(Op::Jump, 1, 0), &at, &[3]);
        assert!(dest[3] == Incoming::Normal);
        Incoming::observe(
            &mut dest,
            &jit,
            0,
            branch(Op::JumpIfNot, 1, 2),
            &at,
            &[1, 3],
        );
        assert!(dest[3] == Incoming::Normal);
    }
}
