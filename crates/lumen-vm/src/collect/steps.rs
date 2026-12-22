//! Collections in pieces, for a program that must not stop for long (a game between two frames).
//!
//! A whole [`collect`](super::collect) walks every box and then empties all the garbage, so it takes
//! as long as the heap is large. Here the work follows what the program makes instead:
//!
//! - *Young* boxes are those made since the last look at them. One look is a set collection over them
//!   alone: what refers to them from elsewhere counts as a holder from outside. The survivors are
//!   *old* from then on (a bit that stays in the box).
//! - A *round* looks for old garbage. It estimates in slices, while the program runs in between, what
//!   is reachable: count the references, mark from the boxes that have more, gather the old boxes left
//!   without a mark. The estimate is out of date as soon as the program runs, so it decides nothing.
//!   The candidates are split into groups that do not refer to each other, and a set collection over
//!   each group, against the graph as it is then, tells garbage from the rest. A wrong estimate costs
//!   a candidate too many, or leaves garbage for the next round.
//! - What either finds is *condemned*: evicted from the language's tables and dead to every weak
//!   handle. Emptying it, which is most of the work, is done in slices as well.
//!
//! The slices grow with the boxes the program has gained since the last one ([`Heap::keep_up`]), so a
//! program that makes no garbage pays nothing. One with time to spare gives it ([`Heap::collect_until`]).

use super::{condemn, drain_some, examine, reset_boxes, view, CollectHost, Counter, Join, Marker, Scratch, Stats, MARK_STEP};
use crate::heap::{Cursor, Gc, GcPayload, Heap, MAX_GC_INDEX};
use alloc::vec::Vec;
use core::cell::Cell;
use web_time::Instant;

#[cfg(test)]
mod tests;

/// Boxes gained before the next look at the young ones: about half a millisecond of work.
const YOUNG: i64 = 4096;
/// Boxes gained before the next safe point is asked for.
const GRAIN: i64 = 1024;
/// Survivors of the young looks before the first round, and the least before any other.
const ROUND: usize = 8192;
/// Candidates checked at once, unless a group is larger.
const GROUP: usize = 4096;
/// Work of a round for each box gained. A round takes four to five units a box, so it ends before the
/// heap has grown by half.
const ROUND_WORK: usize = 10;
/// Condemned boxes emptied for each box gained.
const EMPTY: usize = 2;
/// Units of work between two looks at the clock, and boxes emptied.
const CLOCK: usize = 128;
const EMPTY_CLOCK: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    /// Clear what an abandoned round left in the boxes.
    Reset,
    Count,
    Mark,
    Gather,
    /// Join the candidates that refer to each other, from this one on.
    Join(usize),
    /// Check the groups, from the one of this candidate on.
    Check(usize),
}

/// How far the collections of a heap are. It belongs to the heap: the marks of a round are in the
/// boxes, so two owners of one heap must not each have a round of their own.
pub(crate) struct Steps<T: GcPayload> {
    phase: Phase,
    /// The round has not done anything yet.
    fresh: bool,
    at: Cursor,
    /// Where to go on in the payload at `at`.
    from: usize,
    /// The slab's count of trims when the round began: one moves the chunks under the cursor.
    trims: u32,
    /// Marked boxes to trace, and from where. Counted, as the program may drop them meanwhile.
    marked: Vec<(Gc<T>, usize)>,
    /// Reachable boxes with weak edges: they join the candidates, for their edges to be swept.
    weak: Vec<Gc<T>>,
    candidates: Vec<Option<Gc<T>>>,
    groups: Join,
    condemned: Vec<Gc<T>>,
    /// Live boxes when the last step ended.
    seen: i64,
    /// Boxes gained since the last look at the young ones.
    young: i64,
    /// Units of work the round owes for the boxes gained.
    owed: usize,
    /// Boxes that became old since the last round began, and how many begin the next.
    promoted: usize,
    round_at: usize,
    /// Boxes that had become old when this round began, and the garbage it found.
    looked_for: usize,
    found: usize,
    /// Nanoseconds that a box is expected to take in the next look: from the last one.
    pace: u64,
}

impl<T: GcPayload> Steps<T> {
    pub(crate) const fn new() -> Steps<T> {
        Steps {
            phase: Phase::Idle,
            fresh: false,
            at: Cursor::NONE,
            from: 0,
            trims: 0,
            marked: Vec::new(),
            weak: Vec::new(),
            candidates: Vec::new(),
            groups: Join::new(),
            condemned: Vec::new(),
            seen: 0,
            young: 0,
            owed: 0,
            promoted: 0,
            round_at: ROUND,
            looked_for: 0,
            found: 0,
            pace: 100,
        }
    }
}

impl<T: GcPayload> Drop for Steps<T> {
    /// The heap goes, and its boxes with it: like any box still alive then, those held here are not
    /// torn down (their language may be gone already). [`Heap::settle`] is the orderly way.
    fn drop(&mut self) {
        core::mem::take(&mut self.marked).into_iter().for_each(core::mem::forget);
        core::mem::take(&mut self.weak).into_iter().for_each(core::mem::forget);
        core::mem::take(&mut self.candidates).into_iter().for_each(core::mem::forget);
        core::mem::take(&mut self.condemned).into_iter().for_each(core::mem::forget);
    }
}

/// What a step may still do.
struct Budget {
    /// Boxes to empty, and units of a round.
    empty: usize,
    round: usize,
    until: Option<Instant>,
}

impl Budget {
    fn over(&self) -> bool {
        self.until.is_some_and(|t| Instant::now() >= t)
    }

    /// How many boxes there is time for, when one takes `nanos`.
    fn boxes(&self, nanos: u64) -> usize {
        self.until.map_or(usize::MAX, |t| (t.saturating_duration_since(Instant::now()).as_nanos() as u64 / nanos) as usize)
    }
}

/// The number of live boxes that makes something due.
pub(crate) type Due = Cell<i64>;
/// Nothing is ever due, but the heap notes its new boxes for [`Heap::collect_for`].
const WATCHED: i64 = i64::MAX - 1;

impl<T: GcPayload> Heap<T> {
    /// Ask the running code for a safe point ([`request_safepoint`]) from `live` boxes on, where
    /// [`Heap::step_due`] then holds. Each step sets the next one. A heap that nobody asked this of
    /// never does.
    ///
    /// [`request_safepoint`]: crate::exec::attention::request_safepoint
    pub fn poll_at(&self, live: i64) {
        self.due.set(live);
    }

    /// Whether as many boxes are alive as [`Heap::poll_at`] or the last step said.
    #[inline(always)]
    pub fn step_due(&self) -> bool {
        self.live_objects() >= self.due.get()
    }

    /// Do as much as the boxes gained since the last step ask for. `host` reports, with a box, every
    /// edge that its payload does not ([`CollectHost::count_node`] and [`CollectHost::trace_node`]);
    /// one that it leaves out keeps its target alive. Returns what a round found when it ended now.
    pub fn keep_up<H: CollectHost<T>>(&self, host: &mut H) -> Option<Stats> {
        let mut steps = self.steps.try_borrow_mut().ok()?;
        let gained = (self.live_objects() - steps.seen).max(0);
        steps.young += gained;
        steps.owed = match steps.phase {
            Phase::Idle => 0,
            _ => steps.owed.saturating_add(gained as usize * ROUND_WORK),
        };
        let budget = Budget { empty: gained as usize * EMPTY, round: steps.owed, until: None };
        drop(steps);
        self.step(host, budget).1
    }

    /// Collect until `until`, or until there is nothing worth doing: returns whether it came to that.
    /// For the time a program has left, such as that before the next frame. (A group of boxes that
    /// refer to each other is checked at once and may take longer.)
    pub fn collect_until<H: CollectHost<T>>(&self, host: &mut H, until: Instant) -> (bool, Option<Stats>) {
        let Ok(mut steps) = self.steps.try_borrow_mut() else { return (true, None) };
        steps.young += (self.live_objects() - steps.seen).max(0);
        drop(steps);
        self.step(host, Budget { empty: usize::MAX, round: usize::MAX, until: Some(until) })
    }

    /// [`Heap::collect_until`] `time` from now, for a heap that nobody asked to be polled: its garbage
    /// waits for these calls. The first one makes the heap note its new boxes and looks for garbage
    /// among those it has.
    pub fn collect_for<H: CollectHost<T>>(&self, host: &mut H, time: core::time::Duration) -> bool {
        let until = Instant::now() + time;
        if self.due.get() == i64::MAX {
            self.due.set(WATCHED);
            // SAFETY: a live box.
            self.for_each_live(|b| unsafe { (*b).gc_set_old() });
            if let Ok(mut steps) = self.steps.try_borrow_mut() {
                steps.seen = self.live_objects();
                steps.promoted = steps.seen.max(0) as usize;
            }
        }
        self.collect_until(host, until).0
    }

    /// Empty what is condemned and forget about a round that is under way, so that the heap is as
    /// other collections and a change of owner need it.
    pub fn settle(&self) {
        let Ok(mut steps) = self.steps.try_borrow_mut() else { return };
        steps.abandon();
        let held = (core::mem::take(&mut steps.marked), core::mem::take(&mut steps.weak), core::mem::take(&mut steps.candidates));
        drop(steps);
        drop(held);
        let mut all = usize::MAX;
        self.empty(&mut all, None);
        self.rest();
    }

    /// Condemned boxes that wait to be emptied.
    pub fn condemned(&self) -> usize {
        self.steps.try_borrow().map_or(0, |s| s.condemned.len())
    }

    /// After a whole collection: every box was looked at, so all of them are old.
    pub(super) fn looked_at_all(&self) {
        if let Ok(mut steps) = self.steps.try_borrow_mut() {
            steps.young = 0;
            steps.promoted = 0;
        }
        self.rest();
    }

    fn rest(&self) {
        let Ok(mut steps) = self.steps.try_borrow_mut() else { return };
        steps.seen = self.live_objects();
        if self.due.get() < WATCHED {
            self.due.set(steps.seen + GRAIN);
        }
    }

    fn step<H: CollectHost<T>>(&self, host: &mut H, mut budget: Budget) -> (bool, Option<Stats>) {
        let idle = budget.until.is_some();
        let mut ended = None;
        let mut empty = budget.empty;
        let done = loop {
            if !self.empty(&mut empty, budget.until) && idle {
                break false;
            }
            let mut steps = self.steps.borrow_mut();
            if steps.young >= if idle { GRAIN } else { YOUNG } {
                if budget.boxes(steps.pace) < steps.young as usize {
                    // Not for ever, though: the last look may have been a slow one, or no budget enough.
                    steps.pace -= steps.pace / 4;
                    break false;
                }
                steps.look_at_young(self, host);
                if idle {
                    continue;
                }
            }
            if steps.phase == Phase::Idle {
                let least = if idle { (self.live_objects().max(0) as usize / 16).max(ROUND / 4) } else { steps.round_at };
                if steps.promoted < least {
                    break true;
                }
                steps.begin(self);
            }
            if steps.advance(self, host, &mut budget) {
                ended = Some(steps.end(self));
                if idle {
                    continue;
                }
            }
            steps.owed = budget.round;
            break false;
        };
        self.rest();
        (done, ended)
    }

    /// Empty condemned boxes. Returns whether none is left.
    fn empty(&self, most: &mut usize, until: Option<Instant>) -> bool {
        // One at a time: what dies with a box may run code of the language's own.
        let mut n = 0;
        loop {
            let Some(node) = self.steps.borrow_mut().condemned.pop() else { return true };
            if *most == 0 || (n % EMPTY_CLOCK == 0 && until.is_some_and(|t| Instant::now() >= t)) {
                self.steps.borrow_mut().condemned.push(node);
                return false;
            }
            T::clear_box(&node);
            drop(node);
            *most -= 1;
            n += 1;
        }
    }
}

impl<T: GcPayload> Steps<T> {
    /// A set collection over the boxes made since the last one.
    fn look_at_young<H: CollectHost<T>>(&mut self, heap: &Heap<T>, host: &mut H) {
        let begin = Instant::now();
        let state = heap.scratch.replace(Scratch::Dirty);
        if matches!(state, Scratch::Dirty | Scratch::Probing(_)) {
            reset_boxes(heap);
            self.abandon();
        }
        let mut set = Vec::with_capacity(self.young.max(0) as usize);
        heap.slab.take_young(|b| {
            // SAFETY: a live box; the handle is counted.
            let node = unsafe { view(b) };
            if !node.gc_old() && !node.gc_condemned() {
                set.push((*node).clone());
            }
        });
        let all = set.len();
        let (mut stats, garbage) = examine(heap, &mut set, host);
        for node in &set {
            node.gc_set_old();
            if self.phase == Phase::Mark && !node.gc_marked() {
                node.gc_set_mark();
                self.marked.push((node.clone(), 0));
            }
        }
        self.promoted += set.len();
        drop(set);
        condemn(host, garbage, &mut stats, &mut self.condemned);
        host.after_sweep(&stats);
        heap.scratch.set(if matches!(state, Scratch::Stepping) { Scratch::Stepping } else { Scratch::Clean });
        self.young = 0;
        self.pace = (begin.elapsed().as_nanos() as u64 / all.max(1) as u64).clamp(20, 2000);
    }

    fn begin(&mut self, heap: &Heap<T>) {
        self.trims = heap.slab.trims();
        self.phase = Phase::Count;
        self.fresh = true;
        self.at = Cursor::NONE;
        self.from = 0;
        self.looked_for = core::mem::take(&mut self.promoted);
        self.found = 0;
        self.owed = 0;
    }

    /// The marks of the round are void. (The boxes keep them until they are reset.)
    fn abandon(&mut self) {
        self.phase = Phase::Idle;
        self.promoted = self.promoted.max(self.round_at);
        self.groups.clear();
    }

    fn end(&mut self, heap: &Heap<T>) -> Stats {
        let live = heap.live_objects().max(0) as usize;
        // Few candidates died: the heap grows with live data, so the next round can wait.
        self.round_at = (if self.found < self.looked_for / 8 { live } else { live / 4 }).max(ROUND);
        self.phase = Phase::Idle;
        self.candidates = Vec::new();
        self.groups.clear();
        heap.scratch.set(Scratch::Clean);
        Stats { garbage: self.found, marked: live, ..Stats::default() }
    }

    /// Go on with the round. Returns whether it ended.
    fn advance<H: CollectHost<T>>(&mut self, heap: &Heap<T>, host: &mut H, budget: &mut Budget) -> bool {
        let sound = match heap.scratch.get() {
            Scratch::Clean => self.fresh,
            Scratch::Stepping => !self.fresh && (self.trims == heap.slab.trims() || matches!(self.phase, Phase::Join(_) | Phase::Check(_))),
            _ => false,
        };
        self.fresh = false;
        if !sound {
            // Something else used the boxes meanwhile, or the chunks are in another order.
            self.restart();
            self.phase = Phase::Reset;
        }
        heap.scratch.set(Scratch::Dirty);
        let ended = loop {
            let work = budget.round.min(CLOCK);
            if work == 0 || budget.over() {
                break false;
            }
            if self.at.is_none() {
                self.trims = heap.slab.trims();
                self.at = Cursor::ALL;
            }
            let spent = match self.phase {
                Phase::Idle => break true,
                Phase::Reset => self.walk(heap, work, |_, node, _| {
                    node.gc_reset();
                    None
                }),
                Phase::Count => {
                    let mut counter = Counter::new(false);
                    self.walk(heap, work, |_, node, from| {
                        if node.gc_condemned() {
                            return None;
                        }
                        let next = T::trace(&node.borrow(), from, MARK_STEP, &mut counter);
                        if from == 0 {
                            host.count_node(node, &mut counter);
                        }
                        next
                    })
                }
                Phase::Mark => self.mark(heap, host, work),
                Phase::Gather => self.walk(heap, work, |steps, node, _| {
                    let candidate = node.gc_old() && !node.gc_marked() && !node.gc_condemned();
                    node.gc_reset();
                    if candidate && steps.candidates.len() < MAX_GC_INDEX {
                        steps.candidates.push(Some(node.clone()));
                        node.gc_note_index(steps.candidates.len());
                    }
                    None
                }),
                Phase::Join(i) => self.join(host, i, work),
                Phase::Check(i) => self.check(heap, host, i, budget.boxes(self.pace).clamp(GRAIN as usize, GROUP)),
            };
            budget.round = budget.round.saturating_sub(spent.max(1));
            if spent == 0 {
                self.at = Cursor::NONE;
                self.from = 0;
                self.phase = match self.phase {
                    Phase::Reset => Phase::Count,
                    Phase::Count => {
                        host.extra_edges(&mut Counter::new(false));
                        Phase::Mark
                    }
                    Phase::Mark => Phase::Gather,
                    Phase::Gather => {
                        for node in core::mem::take(&mut self.weak) {
                            if node.gc_refs() == 0 && self.candidates.len() < MAX_GC_INDEX {
                                node.gc_note_index(self.candidates.len() + 1);
                                self.candidates.push(Some(node));
                            }
                        }
                        self.groups.start(self.candidates.len());
                        Phase::Join(0)
                    }
                    Phase::Join(_) => Phase::Check(0),
                    Phase::Check(_) | Phase::Idle => break true,
                };
            }
        };
        heap.scratch.set(Scratch::Stepping);
        ended
    }

    fn restart(&mut self) {
        self.at = Cursor::NONE;
        self.from = 0;
        self.marked.clear();
        self.weak.clear();
        self.candidates.clear();
        self.groups.clear();
    }

    /// Visit about `work` boxes from the cursor on. `visit` gets the position to trace from and
    /// returns where to go on with the same box. 0 ends the walk.
    fn walk(&mut self, heap: &Heap<T>, work: usize, mut visit: impl FnMut(&mut Self, &Gc<T>, usize) -> Option<usize>) -> usize {
        let mut at = self.at;
        let mut long = 0;
        let spent = heap.slab.visit_slice(&mut at, false, work, |b| {
            let from = core::mem::take(&mut self.from);
            let Some(b) = b else { return false };
            // SAFETY: a live box; the view does not outlive the visit.
            let next = visit(self, unsafe { &view(b) }, from);
            self.from = next.unwrap_or(0);
            long += next.map_or(0, |_| MARK_STEP / 16);
            next.is_some()
        });
        self.at = at;
        if spent == 0 { 0 } else { spent + long }
    }

    /// Trace marked boxes, and find more of them: those with holders that no box accounts for.
    fn mark<H: CollectHost<T>>(&mut self, heap: &Heap<T>, host: &mut H, work: usize) -> usize {
        let mut m = Marker::estimate();
        // Until the end, for a box may be held here alone.
        let held = core::mem::take(&mut self.marked);
        for (node, from) in &held {
            m.resume(node, *from);
        }
        let mut spent = drain_some(host, &mut m, work);
        while spent < work && !m.has_work() {
            let walked = self.walk(heap, (work - spent).min(64), |_, node, _| {
                if node.strong() > node.gc_refs() && !node.gc_condemned() {
                    m.mark(node);
                }
                None
            });
            if walked == 0 {
                break;
            }
            spent += walked + drain_some(host, &mut m, work - spent.min(work));
        }
        // The language's own nodes are few, and cannot wait where the program may drop them.
        while host.mark_step(&mut m) {}
        let ended = spent == 0 && !m.has_work();
        // SAFETY: marked boxes are alive, as nothing was released since.
        self.marked.extend(m.pause().map(|(p, from)| unsafe { ((*view(p)).clone(), from) }));
        self.weak.extend(m.take_weak_holders().into_iter().map(|p| unsafe { (*view(p)).clone() }));
        drop(held);
        if ended { 0 } else { spent.max(1) }
    }

    /// Join the candidates that candidate `i` and those after it refer to.
    fn join<H: CollectHost<T>>(&mut self, host: &mut H, i: usize, work: usize) -> usize {
        let end = (i + work).min(self.candidates.len());
        for k in i..end {
            let Some(node) = &self.candidates[k] else { continue };
            let mut edges = Counter::joining(core::mem::take(&mut self.groups), k);
            T::trace(&node.borrow(), 0, usize::MAX, &mut edges);
            host.count_node(node, &mut edges);
            self.groups = edges.joined();
        }
        self.phase = Phase::Join(end);
        end - i
    }

    /// Check the next groups of candidates, about `most` boxes, by a set collection.
    fn check<H: CollectHost<T>>(&mut self, heap: &Heap<T>, host: &mut H, i: usize, most: usize) -> usize {
        let mut set = Vec::new();
        let mut next = i;
        while next < self.candidates.len() && set.len() < most {
            if self.candidates[next].is_some() {
                self.groups.each(next, |k| set.extend(self.candidates[k].take()));
            }
            next += 1;
        }
        self.phase = Phase::Check(next);
        let count = set.len();
        if count == 0 {
            return next - i;
        }
        // Held here alone: they die now.
        set.retain(|node| node.strong() > 1);
        let (mut stats, garbage) = examine(heap, &mut set, host);
        self.found += garbage.len();
        condemn(host, garbage, &mut stats, &mut self.condemned);
        host.after_sweep(&stats);
        count
    }
}
