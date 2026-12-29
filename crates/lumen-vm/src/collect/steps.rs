//! Collections in pieces, for a program that must not stop for long (a game between two frames).
//!
//! A whole [`collect`](super::collect) walks every box and then empties all the garbage, so it takes
//! as long as the heap is large. Here the work follows what the program makes instead:
//!
//! - *Young* boxes are those made since the last look at them, as the heap notes for each. One look is a
//!   set collection over them alone: what refers to them from elsewhere counts as a holder from outside.
//!   The survivors are *old* from then on.
//! - A *round* looks for old garbage, once the program holds more boxes than after the last one by some
//!   part. It estimates in slices, while the program runs in between, what is reachable of the old boxes:
//!   count the references, mark from the boxes that have more, gather those left without a mark. The
//!   estimate is out of date as soon as the program runs, so it decides nothing. The candidates are split
//!   into groups that do not refer to each other, and a set collection over each group, against the graph
//!   as it is then, tells garbage from the rest. A wrong estimate costs a candidate too many, or leaves
//!   garbage for the next round.
//! - What either finds is *condemned*: evicted from the language's tables and dead to every weak
//!   handle. Young garbage is emptied at once, as the cache has it. Emptying the other, which is most of
//!   the work, is done in slices as well.
//!
//! The slices grow with the boxes the program has gained since the last one ([`Heap::keep_up`]), so a
//! program that makes no garbage pays nothing. One with time to spare gives it ([`Heap::collect_until`]).

use super::{after_marks, Among, condemn, drain_some, examine, mark_held, reset_boxes, view, CollectHost, Counter, Join, Marker, Scratch, Stats, Tally, MARK_STEP};
use crate::exec::attention::{request_safepoint, suggest_safepoint};
use crate::heap::{bury, fetch_at, fetch_held, Cursor, Gc, GcBox, GcPayload, Heap, Reaper, RealmCounters, Scope, WeakGc, MAX_GC_INDEX};
use alloc::vec::Vec;
use web_time::Instant;

#[cfg(test)]
mod tests;

/// Boxes gained before the next look at the young ones: a fraction of a millisecond of work. What lives
/// through one costs more than what dies young, so they are not to come too often: while many do, there are
/// more boxes from one to the next, up to a bound for the time that one takes.
const YOUNG: i64 = 8192;
const MOST_YOUNG: i64 = 4 * YOUNG;
/// Boxes gained before the next safe point is asked for while there is a round, or garbage to empty.
const GRAIN: i64 = 1024;
/// Boxes gained past that before native code is left for it. More of them would not be in the cache for the
/// next look.
const LATE: i64 = 4 * GRAIN;
/// The least growth before a round.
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
/// How many boxes later the one is that is fetched while one is looked at.
const FETCH: usize = 8;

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
    /// The marks of the round. Reachable boxes with weak edges join the candidates in the end, for those
    /// edges to be swept.
    marker: Option<Marker<T>>,
    /// The program may drop them meanwhile, which is not to wait for the round.
    candidates: Vec<Option<WeakGc<T>>>,
    groups: Join,
    condemned: Vec<Gc<T>>,
    /// The list of the last look at the young boxes, for its memory: it is empty.
    young_list: Vec<*const GcBox<T>>,
    /// Live boxes when the last step ended.
    seen: i64,
    /// Boxes gained since the last look at the young ones.
    young: i64,
    /// How many of them make the next look due.
    young_at: i64,
    /// Units of work the round owes for the boxes gained.
    owed: usize,
    /// How many of the boxes that there were when the last round began it left alive, and how many more
    /// boxes than those begin the next.
    level: i64,
    round_at: usize,
    /// How many boxes there were when the round began, and the garbage it found.
    began: i64,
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
            marker: None,
            candidates: Vec::new(),
            groups: Join::new(),
            condemned: Vec::new(),
            young_list: Vec::new(),
            seen: 0,
            young: 0,
            young_at: YOUNG,
            owed: 0,
            level: 0,
            round_at: ROUND,
            began: 0,
            found: 0,
            pace: 100,
        }
    }
}

impl<T: GcPayload> Drop for Steps<T> {
    /// The heap goes, and its boxes with it: like any box still alive then, those held here are not
    /// torn down (their language may be gone already). [`Heap::settle`] is the orderly way.
    fn drop(&mut self) {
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

/// Nothing is ever due, but the heap notes its new boxes for [`Heap::collect_for`].
const WATCHED: i64 = RealmCounters::NEVER - 1;

impl<T: GcPayload> Heap<T> {
    /// Ask the running code for a safe point ([`request_safepoint`]) from `live` boxes on, where
    /// [`Heap::step_due`] then holds. Each step sets the next one. A heap that nobody asked this of
    /// never does.
    pub fn poll_at(&self, live: i64) {
        self.watch();
        self.set_due(live);
        if let Ok(mut steps) = self.steps.try_borrow_mut() {
            steps.level = live;
        }
    }

    /// Note the new boxes from now on. Those there are count as old ones.
    fn watch(&self) {
        if self.due() == RealmCounters::NEVER {
            self.slab.take_young(|_| {});
            self.set_due(WATCHED);
        }
    }

    /// Whether as many boxes are alive as [`Heap::poll_at`] or the last step said.
    #[inline(always)]
    pub fn step_due(&self) -> bool {
        self.counters().left() <= 0
    }

    /// A step is due: ask for a safe point, which can wait until it is [`LATE`].
    #[cold]
    #[inline(never)]
    pub(crate) fn ask_for_step(&self) {
        if self.live_objects() - self.due() < LATE {
            suggest_safepoint();
        } else {
            request_safepoint();
        }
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
        if self.due() == RealmCounters::NEVER {
            self.watch();
            if let Ok(mut steps) = self.steps.try_borrow_mut() {
                steps.seen = self.live_objects();
            }
        }
        self.collect_until(host, until).0
    }

    /// Empty what is condemned and forget about a round that is under way, so that the heap is as
    /// other collections and a change of owner need it.
    pub fn settle(&self) {
        let Ok(mut steps) = self.steps.try_borrow_mut() else { return };
        steps.abandon(self);
        drop(steps);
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
            steps.level = self.live_objects();
        }
        self.rest();
    }

    fn rest(&self) {
        let Ok(mut steps) = self.steps.try_borrow_mut() else { return };
        steps.seen = self.live_objects();
        if self.due() < WATCHED {
            let idle = steps.phase == Phase::Idle && steps.condemned.is_empty();
            let next = (steps.young_at - steps.young).min(steps.round_at as i64 - (steps.seen - steps.level));
            self.set_due(steps.seen + if idle { next.max(GRAIN) } else { GRAIN });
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
            if steps.young >= if idle { GRAIN } else { steps.young_at } {
                if budget.boxes(steps.pace) < steps.young as usize {
                    // Not for ever, though: the last look may have been a slow one, or no budget enough.
                    steps.pace -= steps.pace / 4;
                    break false;
                }
                let begin = Instant::now();
                let (looked_at, mut garbage, reaper) = steps.look_at_young(self, host);
                drop(steps);
                self.slab.release_batch(garbage.len(), || match reaper {
                    Some(reaper) => reaper.end(&mut garbage),
                    None => bury(&mut garbage, |_| false),
                });
                steps = self.steps.borrow_mut();
                steps.pace = (begin.elapsed().as_nanos() as u64 / looked_at.max(1) as u64).clamp(20, 2000);
                if idle {
                    continue;
                }
            }
            if steps.phase == Phase::Idle {
                let least = if idle { (self.live_objects().max(0) as usize / 16).max(ROUND / 4) } else { steps.round_at };
                if steps.in_use(self).saturating_sub(steps.level) < least as i64 {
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
            {
                let steps = self.steps.borrow();
                let ahead = |k: usize| steps.condemned.len().checked_sub(k).map(|at| &steps.condemned[at]);
                ahead(FETCH).into_iter().for_each(|later| fetch_at(Gc::as_ptr(later)));
                ahead(FETCH / 2).into_iter().for_each(|later| fetch_held(later));
            }
            T::clear_box(&node);
            drop(node);
            *most -= 1;
            n += 1;
        }
    }
}

impl<T: GcPayload> Steps<T> {
    /// A set collection over the boxes made since the last one. Returns how many these are and the garbage
    /// among them that is still there, which is condemned, and who is to have the rest if it did away with some.
    ///
    /// It goes over plain pointers: to hold each box for the time would take as long as to look at it.
    fn look_at_young<'h, H: CollectHost<T>>(&mut self, heap: &'h Heap<T>, host: &mut H) -> (usize, Vec<Gc<T>>, Option<Reaper<'h, T>>) {
        let state = heap.scratch.replace(Scratch::Dirty);
        if matches!(state, Scratch::Dirty | Scratch::Probing(_)) {
            reset_boxes(heap);
            self.abandon(heap);
        }
        let mut young = core::mem::take(&mut self.young_list);
        let mut among = Among::<T, H, true>::new(Scope::Young, host);
        heap.slab.each_young(|b| {
            young.push(b.cast_const());
            // SAFETY: a live box.
            unsafe { among.from(b) };
        });
        among.end();
        let looked_at = young.len();
        let (marked, weak_holders) = mark_held(heap, young.iter().copied(), Scope::Young, 0, host);

        let marks_needed = H::FINALIZES || !weak_holders.is_empty();
        let mut reaper = (T::DIES_IN_ANY_ORDER && !marks_needed && host.knows_only_sides()).then(|| Reaper::new(heap));
        let mut garbage = Vec::with_capacity(if reaper.is_some() { 0 } else { looked_at.saturating_sub(marked) });
        let mut held = Vec::new();
        let (mut kept, mut gone) = (0, 0);
        for at in 0..looked_at {
            let p = young[at];
            // SAFETY: no box of the list is released before the end of the walk but by the reaper, which gets each
            // once. Others that die wait for it.
            let node = unsafe { view(p) };
            if node.gc_marked() {
                if H::FINALIZES {
                    held.push((*node).clone());
                }
                if !marks_needed {
                    node.gc_end_new();
                }
                young[kept] = p;
                kept += 1;
            // SAFETY: without a mark it is garbage.
            } else if reaper.as_mut().is_some_and(|reaper| unsafe { reaper.take(p) }) {
                gone += 1;
            } else {
                garbage.push((*node).clone());
            }
        }
        young.truncate(kept);
        let mut stats = Stats { marked, ..Stats::default() };
        if marks_needed {
            held.extend(after_marks(weak_holders, Scope::Young, &mut garbage, host, &mut stats));
            young.extend(held.iter().map(Gc::as_ptr));
            // SAFETY: finalizers alone could have released any of them, which are held then.
            young.iter().for_each(|&p| unsafe { (*p).gc_end_new() });
        }
        garbage.iter().for_each(|node| node.gc_end_new());
        if let (Phase::Mark, Some(marker)) = (self.phase, &mut self.marker) {
            // The round has counted no reference to them, and is over the boxes that held any.
            young.iter().for_each(|&p| marker.mark(unsafe { &*p }));
        }
        young.clear();
        self.young_list = young;
        drop(held);
        condemn(host, &mut garbage, &mut stats);
        stats.garbage += gone;
        host.after_sweep(&stats);
        heap.scratch.set(if matches!(state, Scratch::Stepping) { Scratch::Stepping } else { Scratch::Clean });
        self.young = 0;
        let live = looked_at - garbage.len() - gone;
        if live > looked_at / 2 {
            self.young_at = (self.young_at * 2).min(MOST_YOUNG);
        } else if live < looked_at / 8 {
            self.young_at = (self.young_at / 2).max(YOUNG);
        }
        (looked_at, garbage, reaper)
    }

    /// Live boxes, but for those that wait to be emptied.
    fn in_use(&self, heap: &Heap<T>) -> i64 {
        heap.live_objects() - self.condemned.len() as i64
    }

    fn begin(&mut self, heap: &Heap<T>) {
        self.trims = heap.slab.trims();
        self.phase = Phase::Count;
        self.fresh = true;
        self.at = Cursor::NONE;
        self.from = 0;
        self.began = self.in_use(heap);
        self.found = 0;
        self.owed = 0;
    }

    /// The marks of the round are void. (The boxes keep them until they are reset.)
    fn abandon(&mut self, heap: &Heap<T>) {
        self.restart();
        self.phase = Phase::Idle;
        self.level = self.level.min(heap.live_objects() - self.round_at as i64);
    }

    fn end(&mut self, heap: &Heap<T>) -> Stats {
        let live = self.in_use(heap).max(0) as usize;
        // Little of what the heap had gained was garbage: it grows with live data, so the next round can wait.
        let few = (self.found as i64) < (self.began - self.level) / 8;
        self.round_at = (if few { live } else { live / 2 }).max(ROUND);
        self.level = self.began - self.found as i64;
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
                    let mut counter = Counter::new(Scope::Old);
                    let mut tally = Tally::<T, false>::new(Scope::Old);
                    let spent = self.walk(heap, work, |_, node, from| {
                        if !node.gc_within(Scope::Old) {
                            return None;
                        }
                        let next = node.trace(from, MARK_STEP, &mut tally);
                        if from == 0 {
                            host.count_node(node, &mut counter);
                        }
                        next
                    });
                    tally.end();
                    spent
                }
                Phase::Mark => self.mark(heap, host, work),
                Phase::Gather => self.walk(heap, work, |steps, node, _| {
                    let candidate = node.gc_within(Scope::Old) && !node.gc_marked();
                    node.gc_reset();
                    if candidate && steps.candidates.len() < MAX_GC_INDEX {
                        steps.candidates.push(Some(Gc::downgrade(node)));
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
                        host.extra_edges(&mut Counter::new(Scope::Old));
                        Phase::Mark
                    }
                    Phase::Mark => Phase::Gather,
                    Phase::Gather => {
                        for held in self.marker.iter_mut().flat_map(Marker::take_weak_holders) {
                            let Some(node) = held.upgrade() else { continue };
                            if node.gc_refs() == 0 && self.candidates.len() < MAX_GC_INDEX {
                                node.gc_note_index(self.candidates.len() + 1);
                                self.candidates.push(Some(held));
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
        self.marker.take().into_iter().for_each(Marker::release);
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
        let mut m = self.marker.take().unwrap_or_else(Marker::estimate);
        let mut spent = drain_some(host, &mut m, work);
        while spent < work && !m.has_work() {
            let walked = self.walk(heap, (work - spent).min(64), |_, node, _| {
                if node.strong() > node.gc_refs() {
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
        self.marker = Some(m);
        if ended { 0 } else { spent.max(1) }
    }

    /// Have candidate `k`, if there is one, in the cache soon.
    #[inline(always)]
    fn fetch_candidate(&self, k: usize) {
        if let Some(Some(held)) = self.candidates.get(k) {
            fetch_at(held.as_ptr());
        }
    }

    /// Join the candidates that candidate `i` and those after it refer to.
    fn join<H: CollectHost<T>>(&mut self, host: &mut H, i: usize, work: usize) -> usize {
        let end = (i + work).min(self.candidates.len());
        let mut edges = Counter::joining(core::mem::take(&mut self.groups));
        for k in i..end {
            self.fetch_candidate(k + FETCH);
            let Some(held) = self.candidates[k].as_ref().filter(|held| held.strong_count() > 0) else { continue };
            // SAFETY: it is alive, and nothing is released here.
            let node = unsafe { view(held.as_ptr()) };
            edges.join_with(k);
            node.trace(0, usize::MAX, &mut edges);
            host.count_node(&node, &mut edges);
        }
        self.groups = edges.joined();
        self.phase = Phase::Join(end);
        end - i
    }

    /// Check the next groups of candidates, about `most` boxes, by a set collection.
    fn check<H: CollectHost<T>>(&mut self, heap: &Heap<T>, host: &mut H, i: usize, most: usize) -> usize {
        let mut numbers = Vec::new();
        let mut next = i;
        while next < self.candidates.len() && numbers.len() < most {
            self.groups.take(next, |k| numbers.push(k));
            next += 1;
        }
        let mut set = Vec::with_capacity(numbers.len());
        for (at, &k) in numbers.iter().enumerate() {
            if let Some(&later) = numbers.get(at + FETCH) {
                self.fetch_candidate(later);
            }
            set.extend(self.candidates[k].take().and_then(|held| held.upgrade()));
        }
        self.phase = Phase::Check(next);
        let count = set.len();
        if count == 0 {
            return next - i;
        }
        let (mut stats, mut garbage) = examine(heap, &mut set, host);
        self.found += garbage.len();
        condemn(host, &mut garbage, &mut stats);
        self.condemned.append(&mut garbage);
        host.after_sweep(&stats);
        count
    }
}
