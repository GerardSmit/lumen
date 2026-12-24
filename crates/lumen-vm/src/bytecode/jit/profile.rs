//! Branch history is a layout hint, never a proof. Two saturating nibbles
//! share the per-word feedback byte with result kinds. Conditional jumps do
//! not produce results. As for reads, the index is the *last* word, including
//! any auxiliary word. A single observation against the trend cancels a
//! cold hint even if the other counter has already saturated.
//!
//! The byte above them has how many times in a row it went the same way: which way and how often so
//! far (four bits), how often the last time before it changed (three), and whether that was another
//! number than the time before (one).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::frozen::{Frozen, Text};
use super::{
    analyze, ElemClass, ProtoJit, Sample, ViewKinds, FB_ELEM_GREW, FB_ELEM_NAMED, FB_ELEM_PLAIN, FB_ELEM_TEXT, FB_ELEM_VIEW, FB_KINDS, FB_NUM, FB_OTHER,
    FB_STEP_ENTRY, FB_STEP_INDEX, FB_STEP_PAIR,
};
use crate::bytecode::op::ArithOp;
use crate::bytecode::op::CmpOp;
use crate::bytecode::{Insn, Lang, Op};

/// What code tells of a function that ran in place in it, which may be gone by then.
#[derive(Default)]
pub(super) struct Home {
    gone: AtomicBool,
    /// The instructions whose guards kept failing when evaluated on values, by pc, and how much less they
    /// are to assume for that.
    worn: Mutex<Vec<(u32, u8)>>,
    /// The branches that often go where the function does not run in place.
    leaves: Mutex<Vec<u32>>,
}

impl Home {
    /// Whether the function, on whose thread this is, is still there.
    pub(super) fn lives(&self) -> bool {
        !self.gone.load(Ordering::Relaxed)
    }

    pub(super) fn worn(&self) -> Box<[(u32, u8)]> {
        self.worn.lock().unwrap_or_else(PoisonError::into_inner)[..].into()
    }

    pub(super) fn leaves(&self) -> Box<[u32]> {
        self.leaves.lock().unwrap_or_else(PoisonError::into_inner)[..].into()
    }

    /// The function in place is left too often by the branch at `pc`.
    pub(super) fn leave(&self, pc: u32) {
        let mut leaves = self.leaves.lock().unwrap_or_else(PoisonError::into_inner);
        if !leaves.contains(&pc) {
            leaves.push(pc);
        }
    }

    /// The guards of the instruction at `pc` fail in code for which it assumed less by one than `level`.
    pub(super) fn wear(&self, pc: u32, level: u8) {
        let mut worn = self.worn.lock().unwrap_or_else(PoisonError::into_inner);
        match worn.iter_mut().find(|w| w.0 == pc) {
            Some(w) => w.1 = w.1.max(level),
            None => worn.push((pc, level)),
        }
    }
}

/// The [`Home`] of a function, for as long as that is there.
#[derive(Default)]
pub(super) struct HomeOf(pub(super) Arc<Home>);

impl Drop for HomeOf {
    fn drop(&mut self) {
        self.0.gone.store(true, Ordering::Relaxed);
    }
}

/// A conditional jump with this sample jumped or fell through.
#[inline(always)]
pub(in crate::bytecode) fn note_branch(cell: &Cell<Sample>, taken: bool) {
    if taken {
        note_way::<4>(cell);
    } else {
        note_way::<0>(cell);
    }
}

/// A conditional jump with this sample went a way that may not have been counted yet.
pub(super) fn note_new_way(cell: &Cell<Sample>, taken: bool) {
    if cell.get() >> (u32::from(taken) << 2) & 15 == 0 {
        note_branch(cell, taken);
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
    let mut new = old & 0xf0ff | 1 << 8 | (taken as Sample) << 11;
    // Once is what the way out of a loop is taken.
    if run > 1 {
        let same = old >> 12 & RUN == run;
        new = new & 0x0fff | run << 12 | (!same as Sample) << 15;
    }
    new
}

/// A conditional jump with this sample went the way whose count is at bit `AT`.
#[inline(always)]
pub(in crate::bytecode) fn note_way<const AT: u32>(cell: &Cell<Sample>) {
    let old = run_of_branches(cell.get(), AT != 0);
    cell.set(old);
    if old & 15 << AT != 15 << AT {
        cell.set(old + (1 << AT));
    } else if old & 14 << (4 - AT) != 0 {
        // Both ways taken and this one saturated: halve both, so the counts keep the
        // ratio of the two ways (how many iterations a loop runs per exit). Neither
        // reaches zero, so no edge turns rare.
        cell.set((old & 0xff00 | old >> 1 & 0x77) + (1 << AT));
    }
}

/// An instruction with this sample produced `v`.
#[inline(always)]
pub(in crate::bytecode) fn note_kind<L: Lang>(cell: &Cell<Sample>, v: &L::Value) {
    let Some(spec) = L::JIT else { return };
    // SAFETY: every value starts with its tag byte (the layout contract).
    let tag = unsafe { *(v as *const L::Value as *const u8) };
    cell.set(cell.get() | if tag == spec.num_tag { FB_NUM } else { FB_OTHER });
}

/// An element access with this sample had a container of `class`.
#[inline(always)]
pub(in crate::bytecode) fn note_elem(cell: &Cell<Sample>, class: ElemClass) {
    let old = cell.get();
    let new = match class {
        ElemClass::View(k) => {
            let seen = if old & FB_ELEM_VIEW != 0 { old } else { old & ((1 << FB_KINDS) - 1) };
            seen | FB_ELEM_VIEW | ViewKinds::bit(k) << FB_KINDS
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

/// How many elements [`note_count`] keeps apart.
const MOST_COUNT: usize = Sample::MAX as usize - 2;

/// An instruction with this sample took `n` elements.
pub(super) fn note_count(cell: &Cell<Sample>, n: usize) {
    let now = if n > MOST_COUNT { Sample::MAX } else { n as Sample + 1 };
    cell.set(if cell.get() == 0 || cell.get() == now { now } else { Sample::MAX });
}

/// The key of an element access with this sample is no number.
#[inline(always)]
pub(in crate::bytecode) fn note_named(cell: &Cell<Sample>) {
    if cell.get() & FB_ELEM_VIEW == 0 {
        cell.set(cell.get() | FB_ELEM_NAMED);
    }
}

/// A field read with this sample was one of a view, or of something else.
#[inline(always)]
pub(in crate::bytecode) fn note_receiver(cell: &Cell<Sample>, view: bool) {
    cell.set(cell.get() | if view { FB_ELEM_VIEW } else { FB_ELEM_PLAIN });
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

    /// How many elements the instruction ending at `last` took each time.
    fn count(&self, last: usize) -> Option<usize> {
        let n = self.feedback(last);
        (n != 0 && n != Sample::MAX).then(|| n as usize - 1)
    }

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

    /// Whether the instruction ending at `last` read or stored something else than a number.
    fn gave_other(&self, last: usize) -> bool {
        self.feedback(last) & FB_OTHER != 0
    }

    /// Whether the field read ending at `last` saw views, and whether something else.
    fn receivers(&self, last: usize) -> (bool, bool) {
        let f = self.feedback(last);
        (f & FB_ELEM_VIEW != 0, f & FB_ELEM_PLAIN != 0)
    }

    /// The containers an element access ending at `last` saw: whether ordinary (or other) ones,
    /// and views with their kinds.
    fn elem_seen(&self, last: usize) -> (bool, Option<ViewKinds>) {
        let f = self.feedback(last);
        (f & FB_ELEM_PLAIN != 0, (f & FB_ELEM_VIEW != 0).then(|| ViewKinds::of(f >> FB_KINDS)))
    }

    /// How often the conditional jump `insn` at `pc` fell through and how often it jumped,
    /// relative to each other (counts saturate at 15).
    fn branch_counts(&self, pc: usize, insn: Insn) -> (u8, u8) {
        let counts = self.feedback(pc + insn.len as usize - 1);
        (counts as u8 & 15, counts as u8 >> 4)
    }

    /// How often in a row the conditional jump `insn` at `pc` went the same way before it went the
    /// other way once, when that was as often the last two times, and not many.
    fn steady_run(&self, pc: usize, insn: Insn) -> Option<u8> {
        let sample = self.feedback(pc + insn.len as usize - 1);
        let run = sample >> 12 & RUN;
        (sample >> 15 == 0 && run != 0 && run != RUN).then_some(run as u8)
    }

    /// Whether the loop `body`, with the instructions `insns` from its first one on, is left after a few
    /// iterations per entry: one of its exits is taken at least once for every eight times it stays. And how
    /// many iterations the last entries had, if all had as many, else 0; `None` when neither is so. The counts
    /// are four bits, halved together when staying saturates: a loop running long between exits shows two
    /// exits over a saturated count until it next stays.
    fn few_trips(&self, insns: impl Iterator<Item = (usize, Insn)>, body: std::ops::RangeInclusive<usize>) -> Option<(bool, u8)> {
        insns.take_while(|(pc, _)| pc <= body.end()).find_map(|(pc, i)| {
            let (fell, jumped) = self.branch_counts(pc, i);
            let (stay, leave) = if leaves(pc, i, body.clone())? { (fell, jumped) } else { (jumped, fell) };
            let steady = self.steady_run(pc, i);
            let few = leave > 0 && u32::from(stay) < 8 * u32::from(leave) && (stay, leave) != (15, 2);
            (few || steady.is_some()).then(|| (few, steady.unwrap_or(0)))
        })
    }

    /// The share of the runs of the conditional jump `insn` at `pc` that jumped; `None` for
    /// another instruction and one that never ran.
    fn jumped(&self, pc: usize, insn: Insn) -> Option<f32> {
        let (fell, jumped) = self.branch_counts(pc, insn);
        (counted(insn) && fell + jumped != 0).then(|| f32::from(jumped) / f32::from(fell + jumped))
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

impl<L: Lang> crate::bytecode::Proto<L> {
    /// Native code left at `pc`: the interpreter is about to count how the loops around it are
    /// left, but not how often they went on in native code.
    pub(super) fn left_loops(&self, pc: usize) {
        let pc = pc as u32;
        for l in self.jit.leaving.get_or_init(|| self.leaving()) {
            if l.head > pc || pc > l.back {
                continue;
            }
            // One of several times that the loop was left is taken back.
            let shift = u32::from(l.jumping) * 4;
            if let Some(cell) = self.jit.feedback_cell(l.last as usize).filter(|c| c.get() >> shift & 15 > 1) {
                cell.set(cell.get() - (1 << shift));
            }
        }
    }

    /// The conditional jumps that leave a loop, for each loop they leave.
    fn leaving(&self) -> Box<[Leaving]> {
        let insns = self.insns().collect::<Vec<_>>();
        let mut all = Vec::new();
        for &(back, i) in &insns {
            let Some(head) = i.target(back).filter(|_| i.op() == Some(Op::JumpBack)) else { continue };
            for &(at, i) in insns.iter().filter(|x| (head..=back).contains(&x.0)) {
                if let Some(jumping) = leaves(at, i, head..=back) {
                    all.push(Leaving { head: head as u32, back: back as u32, last: at as u32 + u32::from(i.len) - 1, jumping });
                }
            }
        }
        all.into()
    }
}

/// A conditional jump that leaves a loop.
pub(super) struct Leaving {
    head: u32,
    back: u32,
    /// Its last word.
    last: u32,
    /// Whether it leaves by jumping.
    jumping: bool,
}

/// Whether jumping is what leaves the loop at `body`, where one way of the conditional jump `insn`
/// at `pc` does.
pub(super) fn leaves(pc: usize, insn: Insn, body: std::ops::RangeInclusive<usize>) -> Option<bool> {
    let target = insn.target(pc).filter(|_| counted(insn))?;
    let (falling, jumping) = (!body.contains(&(pc + insn.len as usize)), !body.contains(&target));
    (falling != jumping).then_some(jumping)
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
                | Op::Running
                | Op::GetUpvalCell
                | Op::GetCell
                | Op::Not
                | Op::IsKind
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
        let rare = if succ.len() == 2 {
            jit.rare_edge(pc, insn)
        } else {
            None
        };
        for &s in succ {
            let entry = &mut dest[at[s] as usize];
            *entry = match *entry {
                Self::None if rare == Some(s) => Self::Rare,
                _ => Self::Normal,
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
        assert_eq!(jit.branch_counts(0, cmp), (0, 1));
        jit.note_branch(2, false);
        assert_eq!(cells[2].get() & 0xff, 1);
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
            // The saturated way halves the other one, which stays above zero.
            assert_eq!(jit.branch_counts(0, cmp), if taken { (15, 1) } else { (1, 15) });
            assert_eq!(jit.rare_edge(0, cmp), None);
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
