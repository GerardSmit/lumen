//! Branch history is a layout hint, never a proof. Two saturating bytes
//! share the per-word feedback with result kinds. Conditional jumps do
//! not produce results. As for reads, the index is the *last* word, including
//! any auxiliary word. A single observation against the trend cancels a
//! cold hint even if the other counter has already saturated.
//!
//! The byte above them has how many times in a row it went the same way: which way and how often so
//! far (four bits), how often the last time before it changed (three), and whether that was another
//! number than the time before (one).

use crate::bytecode::{PLACE, PLACED};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::frozen::{Frozen, Text};
use super::{
    analyze, ElemClass, ProtoJit, Receivers, Sample, ViewKinds, FB_ELEM_GREW, FB_ELEM_NAMED, FB_ELEM_PLAIN, FB_ELEM_TEXT, FB_ELEM_VIEW, FB_EQ_NUMS, FB_EQ_OTHER, FB_FIELD_OTHER, FB_KINDS, FB_NUM, FB_OTHER,
    FB_STEP_ASKED, FB_STEP_ENTRY, FB_STEP_INDEX, FB_STEP_PAIR, FB_STEP_PLACE, FB_STEP_PLACED, FB_STEP_RESUME, FB_STEP_TEXT,
};
use crate::bytecode::op::ArithOp;
use crate::bytecode::op::CmpOp;
use crate::bytecode::{Insn, Lang, Op};

#[cfg(feature = "jit-profile")]
mod persisted;
#[cfg(feature = "jit-profile")]
pub use persisted::{begin, Recording, MAX_BYTES};

/// What code tells of a function that ran in place in it, which may be gone by then.
#[derive(Default)]
pub(super) struct Home {
    gone: AtomicBool,
    /// The instructions whose guards kept failing when evaluated on values, by pc, and how much less they
    /// are to assume for that.
    worn: Mutex<Vec<(u32, u8)>>,
    #[cfg(feature = "jit-profile")]
    profile: std::sync::OnceLock<u64>,
}

/// Stands in [`Home::wear`] for the ways that code leaves out which is made for the usual ones of a function.
pub(super) const ALL_WAYS: u32 = u32::MAX;

impl Home {
    /// Whether the function, on whose thread this is, is still there.
    pub(super) fn lives(&self) -> bool {
        !self.gone.load(Ordering::Relaxed)
    }

    pub(super) fn worn(&self) -> Box<[(u32, u8)]> {
        self.worn.lock().unwrap_or_else(PoisonError::into_inner)[..].into()
    }

    /// The guards of the instruction at `pc` fail in code for which it assumed less by one than `level`.
    pub(super) fn wear(&self, pc: u32, level: u8) {
        self.raise(pc, level);
        #[cfg(feature = "jit-profile")]
        self.record_wear(pc, level);
    }

    fn raise(&self, pc: u32, level: u8) {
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
        note_way::<8>(cell);
    } else {
        note_way::<0>(cell);
    }
}

/// A conditional jump with this sample went a way that may not have been counted yet.
pub(super) fn note_new_way(cell: &Cell<Sample>, taken: bool) {
    if cell.get() >> (u32::from(taken) << 3) & MOST == 0 {
        note_branch(cell, taken);
    }
}

/// The most that a way of a branch is counted to.
const MOST: Sample = 0xff;
/// The most that is told of how often a branch goes the same way in a row.
const RUN: Sample = 7;
/// Times that a branch went one way, and never the other one, after which that is no longer expected.
const SURE: Sample = 15;

/// `old` with the times in a row counted on.
#[inline(always)]
fn run_of_branches(old: Sample, taken: bool) -> Sample {
    let run = old >> 16 & RUN;
    if old >> 19 & 1 == taken as Sample {
        return if run == RUN { old } else { old + (1 << 16) };
    }
    let mut new = old & !(0xf << 16) | 1 << 16 | (taken as Sample) << 19;
    // Once is what the way out of a loop is taken.
    if run > 1 {
        let same = old >> 20 & RUN == run;
        new = new & !(0xf << 20) | run << 20 | (!same as Sample) << 23;
    }
    new
}

/// A conditional jump with this sample went the way whose count is at bit `AT`.
#[inline(always)]
pub(in crate::bytecode) fn note_way<const AT: u32>(cell: &Cell<Sample>) {
    let old = run_of_branches(cell.get(), AT != 0);
    cell.set(old);
    if old & MOST << AT != MOST << AT {
        cell.set(old + (1 << AT));
    } else if old & (MOST - 1) << (8 - AT) != 0 {
        // Both ways taken and this one saturated: halve both, so the counts keep the
        // ratio of the two ways (how many iterations a loop runs per exit). Neither
        // reaches zero, so no edge turns rare.
        cell.set((old & !0xffff | old >> 1 & 0x7f7f) + (1 << AT));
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

/// An instruction with this sample compared `x` and `y` for equality.
#[inline(always)]
pub(in crate::bytecode) fn note_compared<L: Lang>(cell: &Cell<Sample>, x: &L::Value, y: &L::Value) {
    let number = |v| L::num(v).is_some_and(|n| !n.is_nan());
    let seen = if number(x) && number(y) { FB_EQ_NUMS } else { FB_EQ_OTHER };
    if cell.get() & seen == 0 {
        cell.set(cell.get() | seen);
    }
}

/// An element access with this sample had a container of `class`.
#[inline(always)]
pub(in crate::bytecode) fn note_elem(cell: &Cell<Sample>, class: ElemClass) {
    let old = cell.get();
    let new = match class {
        ElemClass::View(k) => {
            let seen = if old & FB_ELEM_VIEW != 0 { old } else { old & ((1 << FB_KINDS) - 1) };
            seen | FB_ELEM_VIEW | Sample::from(ViewKinds::bit(k)) << FB_KINDS
        }
        ElemClass::Text if old & FB_ELEM_VIEW == 0 => old | FB_ELEM_TEXT,
        _ => old | FB_ELEM_PLAIN,
    };
    if new != old {
        cell.set(new);
    }
}

/// A step of a loop over `over` with this sample went on to `position`.
#[inline(always)]
pub(in crate::bytecode) fn note_step<L: Lang>(cell: &Cell<Sample>, over: &L::Value, position: &L::Value) {
    if L::asks(position) {
        cell.set(cell.get() | FB_STEP_ASKED);
    } else if L::resumes_body(position) {
        cell.set(cell.get() | FB_STEP_RESUME);
    }
    let (Some(seq), Some(at)) = (L::JIT_SEQUENCE, L::num(position)) else { return };
    // SAFETY: a `VmValue` starts with its tag.
    let tag = unsafe { *std::ptr::from_ref(over).cast::<u8>() };
    let how = match at {
        _ if seq.text.is_some_and(|text| text.tag == tag) => FB_STEP_TEXT,
        at if at >= 0.0 => match at.fract() {
            PLACE => FB_STEP_PLACE,
            PLACED => FB_STEP_PLACED,
            _ => FB_STEP_INDEX,
        },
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

/// A field read with this sample was one of `of`.
#[inline(always)]
pub(in crate::bytecode) fn note_receiver<L: Lang>(cell: &Cell<Sample>, lang: &L, of: &L::Value) {
    let Some(fields) = L::JIT_FIELD else { return };
    // SAFETY: every value starts with its tag byte (the layout contract).
    let tag = unsafe { *(of as *const L::Value as *const u8) };
    let seen = match () {
        () if fields.tags.checked_shr(tag.into()).is_none_or(|t| t & 1 == 0) => FB_FIELD_OTHER,
        () if lang.jit_is_view(of) => FB_ELEM_VIEW,
        () => FB_ELEM_PLAIN,
    };
    cell.set(cell.get() | seen);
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
    pub(in crate::bytecode) fn note_step<L: Lang>(&self, last: usize, over: &L::Value, position: &L::Value) {
        if let Some(cell) = self.feedback_cell(last) {
            note_step::<L>(cell, over, position);
        }
    }

    /// The instruction ending at `last` started a loop over `over` at `position`; at the default value, the loop asks
    /// for an iterator.
    pub fn note_start<L: Lang>(&self, last: usize, over: &L::Value, position: &L::Value) {
        let Some(cell) = self.feedback_cell(last) else { return };
        if L::is_nil(position) {
            cell.set(cell.get() | FB_STEP_ASKED);
        } else {
            note_step::<L>(cell, over, position);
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

    /// Whether the steps of the loop at `last` all gave the index of an element, and whether with that.
    fn steps_placed(&self, last: usize) -> Option<bool> {
        match self.feedback(last) {
            FB_STEP_PLACE => Some(false),
            FB_STEP_PLACED => Some(true),
            _ => None,
        }
    }

    /// Whether the loop with the start or the step at `last` went through texts only.
    fn steps_text(&self, last: usize) -> bool {
        self.feedback(last) == FB_STEP_TEXT
    }

    /// Whether the loop with the start or the step at `last` asked its iterators each time.
    fn steps_asked(&self, last: usize) -> bool {
        self.feedback(last) == FB_STEP_ASKED
    }

    fn steps_resume(&self, last: usize) -> bool {
        self.feedback(last) == FB_STEP_RESUME
    }

    /// Whether the element store ending at `last` added elements to lists and saw nothing else.
    fn elem_grew(&self, last: usize) -> bool {
        self.feedback(last) & (FB_ELEM_VIEW | FB_ELEM_GREW) == FB_ELEM_GREW
    }

    /// Whether the instruction ending at `last` read or stored something else than a number.
    fn gave_other(&self, last: usize) -> bool {
        self.feedback(last) & FB_OTHER != 0
    }

    /// Whether the compare for equality ending at `last` had two numbers each time.
    fn compared_numbers(&self, last: usize) -> bool {
        self.feedback(last) & (FB_EQ_NUMS | FB_EQ_OTHER) == FB_EQ_NUMS
    }

    /// What the field read ending at `last` saw.
    fn receivers(&self, last: usize) -> Receivers {
        let f = self.feedback(last);
        Receivers { views: f & FB_ELEM_VIEW != 0, lists: f & FB_ELEM_PLAIN != 0, others: f & FB_FIELD_OTHER != 0 }
    }

    /// The containers an element access ending at `last` saw: whether ordinary (or other) ones,
    /// and views with their kinds.
    fn elem_seen(&self, last: usize) -> (bool, Option<ViewKinds>) {
        let f = self.feedback(last);
        (f & FB_ELEM_PLAIN != 0, (f & FB_ELEM_VIEW != 0).then(|| ViewKinds::of(f)))
    }

    /// How often the conditional jump `insn` at `pc` fell through and how often it jumped,
    /// relative to each other (counts saturate at [`MOST`]).
    fn branch_counts(&self, pc: usize, insn: Insn) -> (u32, u32) {
        let counts = self.feedback(pc + insn.len as usize - 1);
        (counts & MOST, counts >> 8 & MOST)
    }

    /// How often in a row the conditional jump `insn` at `pc` went the same way before it went the
    /// other way once, when that was as often the last two times, and not many.
    fn steady_run(&self, pc: usize, insn: Insn) -> Option<u8> {
        let sample = self.feedback(pc + insn.len as usize - 1);
        let run = sample >> 20 & RUN;
        (sample >> 23 & 1 == 0 && run != 0 && run != RUN).then_some(run as u8)
    }

    /// The conditional jumps that leave the loop of the instructions `body`, each with the share of the turns
    /// that come to it: many a test is only made once another one has said that there is nothing more.
    fn exits(&self, body: &[(usize, Insn)]) -> Vec<Exit> {
        let at = |pc: usize| body.binary_search_by_key(&pc, |x| x.0).ok();
        let Some(&(head, _)) = body.first() else { return Vec::new() };
        let back = |&(pc, i): &(usize, Insn)| i.target(pc).filter(|&t| head < t && t <= pc).map(|t| t..=pc);
        let inner: Vec<_> = body.iter().filter_map(back).collect();
        let mut turns = vec![0f32; body.len()];
        turns[0] = 1.0;
        let mut exits = Vec::new();
        for (k, &(pc, i)) in body.iter().enumerate() {
            let (n, next) = (turns[k], pc + i.len as usize);
            let (fell, jumped) = if counted(i) { self.branch_counts(pc, i) } else { (0, 0) };
            let mut go = |to: usize, share: f32| {
                // A loop inside is left at some time, by whichever turn of it.
                let done = inner.iter().any(|l| l.contains(&pc) && !l.contains(&to));
                if let Some(to) = at(to).filter(|&to| to > k) {
                    turns[to] = (turns[to] + if done { n } else { n * share }).min(1.0);
                }
            };
            match (i.op(), i.target(pc)) {
                (Some(Op::Jump | Op::JumpX | Op::JumpBack | Op::LoadBool | Op::ForGenPrep), Some(to)) => go(to, 1.0),
                (Some(Op::TailCall | Op::Return), _) => {}
                (_, Some(to)) => {
                    let jumps = if fell + jumped == 0 { 0.5 } else { jumped as f32 / (fell + jumped) as f32 };
                    go(to, jumps);
                    go(next, 1.0 - jumps);
                }
                (_, None) => go(next, 1.0),
            }
            if let Some(jumping) = leaves(pc, i, body) {
                let leave = if jumping { jumped } else { fell } as f32;
                let all = if fell + jumped == 0 { 0.0 } else { (fell + jumped) as f32 / n };
                exits.push(Exit { stay: all - leave, leave, steady: self.steady_run(pc, i).filter(|_| n > 0.99) });
            }
        }
        exits
    }

    /// Whether the loop of the instructions `body` is left after a few iterations per entry: one of its exits is taken at least once for every eight times it stays. And how
    /// many iterations the last entries had, if all had as many, else 0; `None` when neither is so.
    fn few_trips(&self, body: &[(usize, Insn)]) -> Option<(bool, u8)> {
        self.exits(body).iter().find_map(|e| {
            let few = e.leave > 0.0 && e.stay < 8.0 * e.leave;
            (few || e.steady.is_some()).then(|| (few, e.steady.unwrap_or(0)))
        })
    }

    /// Whether such a loop runs many iterations per entry: the first of its exits that was taken more than
    /// once, or that it went past often, is taken seldom.
    fn many_trips(&self, body: &[(usize, Insn)]) -> bool {
        const MANY: f32 = 12.0;
        let first = self.exits(body).iter().find_map(|e| (e.leave > 1.0 || e.stay >= 2.0 * MANY).then_some(e.stay >= MANY * e.leave));
        first == Some(true)
    }

    /// How often the conditional jump `insn` at `pc` jumped and how often it fell through; `None` for another
    /// instruction and one that never ran.
    fn ways(&self, pc: usize, insn: Insn) -> Option<(u32, u32)> {
        let (fell, jumped) = self.branch_counts(pc, insn);
        (counted(insn) && fell + jumped != 0).then_some((jumped, fell))
    }

    /// The share of the runs of the conditional jump `insn` at `pc` that jumped; `None` for
    /// another instruction and one that never ran.
    fn jumped(&self, pc: usize, insn: Insn) -> Option<f32> {
        let (fell, jumped) = self.branch_counts(pc, insn);
        (counted(insn) && fell + jumped != 0).then(|| jumped as f32 / (fell + jumped) as f32)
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
        let jumps = match self.branch_counts(pc, insn) {
            (SURE.., 0) => false,
            (0, SURE..) => true,
            _ => return None,
        };
        let target = insn.target(pc).filter(|_| counted(insn))?;
        (next != target).then_some(if jumps { next } else { target })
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
        if self.untold().contains(&(pc + insn.len as usize - 1)) {
            return None;
        }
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

    /// The last words of the jumps that leave a loop which was left, as the function was called again, without
    /// any of them having been seen to do so: each may be what native code left it by.
    fn untold(&self) -> &[usize] {
        self.untold.get_or_init(|| {
            if !self.again {
                return Box::default();
            }
            let all = leaving(&self.insns().collect::<Vec<_>>());
            let seen = |l: &Leaving| self.jit.feedback(l.last as usize) >> (u32::from(l.jumping) * 8) & MOST != 0;
            let told = |l: &Leaving| all.iter().any(|o| o.head == l.head && seen(o));
            all.iter().filter(|l| !told(l)).map(|l| l.last as usize).collect()
        })
    }
}

impl<L: Lang> crate::bytecode::Proto<L> {
    /// Native code left at `pc`: the interpreter is about to count how the loops around it are
    /// left, but not how often they went on in native code.
    pub(super) fn left_loops(&self, pc: usize) {
        let pc = pc as u32;
        for l in self.jit.leaving.get_or_init(|| leaving(&self.insns().collect::<Vec<_>>())) {
            if l.head > pc || pc > l.back {
                continue;
            }
            // One of several times that the loop was left is taken back.
            let shift = u32::from(l.jumping) * 8;
            if let Some(cell) = self.jit.feedback_cell(l.last as usize).filter(|c| c.get() >> shift & MOST > 1) {
                cell.set(cell.get() - (1 << shift));
            }
        }
    }
}

/// The conditional jumps among `insns` that leave a loop, for each loop they leave.
fn leaving(insns: &[(usize, Insn)]) -> Box<[Leaving]> {
    let mut all = Vec::new();
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for &(back, i) in insns.iter().filter(|x| x.1.op() == Some(Op::JumpBack)) {
        let Some(head) = i.target(back) else { continue };
        match loops.iter_mut().find(|l| l.0 == head) {
            Some(l) => l.1 = back,
            None => loops.push((head, back)),
        }
    }
    for &l in &loops {
        let (head, back) = (l.0, analyze::end_of(l, &loops));
        let body = &insns[insns.partition_point(|x| x.0 < head)..insns.partition_point(|x| x.0 <= back)];
        for &(at, i) in body {
            if let Some(jumping) = leaves(at, i, body) {
                all.push(Leaving { head: head as u32, back: back as u32, last: at as u32 + u32::from(i.len) - 1, jumping });
            }
        }
    }
    all.into()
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

/// A conditional jump that leaves a loop: how many turns of it went on for how many that it ended, and the
/// turns that it lets run each time when that is always the same number.
pub(super) struct Exit {
    stay: f32,
    leave: f32,
    steady: Option<u8>,
}

/// Whether jumping is what leaves the loop of the instructions `body`, where one way of the conditional
/// jump `insn` at `pc` does.
fn leaves(pc: usize, insn: Insn, body: &[(usize, Insn)]) -> Option<bool> {
    let target = insn.target(pc).filter(|_| counted(insn))?;
    let at = |pc: usize| body.binary_search_by_key(&pc, |x| x.0).ok().map(|k| body[k].1);
    let all = body.first()?.0..=body.last()?.0;
    let out = |to: usize| !all.contains(&analyze::leads(at, to));
    let (falling, jumping) = (out(pc + insn.len as usize), out(target));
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
        assert_eq!(cells[2].get() & 0xffff, 1);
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
            for _ in 0..3000 {
                jit.note_branch(1, !taken);
            }
            // The saturated way halves the other one, which stays above zero.
            assert_eq!(jit.branch_counts(0, cmp), if taken { (MOST, 1) } else { (1, MOST) });
            assert_eq!(jit.rare_edge(0, cmp), None);
        }
    }

    fn code(insns: &[Insn]) -> Vec<(usize, Insn)> {
        let mut pc = 0;
        let at = |i: &Insn| {
            pc += i.len as usize;
            (pc - i.len as usize, *i)
        };
        insns.iter().map(at).collect()
    }

    #[test]
    fn an_exit_that_few_turns_come_to_does_not_end_the_loop_early() {
        // 0: goes on at 2 as long as there is something; 1: what ends the loop then.
        let body = code(&[branch(Op::JumpIf, 1, 1), branch(Op::JumpIfNil, 1, 2), branch(Op::Nop, 1, 0), branch(Op::JumpBack, 1, -4)]);
        let run = |turns: usize| {
            let jit = ProtoJit::new(4);
            for _ in 0..40 {
                (0..turns).for_each(|_| jit.note_branch(0, true));
                jit.note_branch(0, false);
                jit.note_branch(1, true);
            }
            (jit.few_trips(&body).is_some_and(|x| x.0), jit.many_trips(&body))
        };
        assert_eq!(run(2), (true, false));
        assert_eq!(run(100), (false, true));
    }

    #[test]
    fn a_loop_inside_does_not_hide_the_exit_behind_it() {
        // 0: another turn of the loop inside, 2: leaves the loop around it.
        let body = code(&[branch(Op::Nop, 1, 0), branch(Op::JumpIfNot, 1, 1), branch(Op::JumpBack, 1, -2), branch(Op::JumpIf, 1, 1), branch(Op::JumpBack, 1, -5)]);
        let jit = ProtoJit::new(5);
        for _ in 0..20 {
            for _ in 0..3 {
                (0..50).for_each(|_| jit.note_branch(1, false));
                jit.note_branch(1, true);
                jit.note_branch(3, false);
            }
            (0..50).for_each(|_| jit.note_branch(1, false));
            jit.note_branch(1, true);
            jit.note_branch(3, true);
        }
        assert_eq!(jit.few_trips(&body), Some((true, 3)));
        assert!(!jit.many_trips(&body));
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
