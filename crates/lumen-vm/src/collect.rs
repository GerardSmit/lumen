//! The cycle collector (trial deletion over a refcounted [`Heap`]).
//!
//! An object whose strong count exceeds the references it receives from other heap nodes has an
//! *external* holder — the native stack, an interpreter field, a side table the host does not
//! report as an edge — so it and everything it reaches is live; everything else is referenced
//! only from unreachable cycles and is reclaimed by clearing its payload. No root enumeration is
//! needed, so a collection may run in the middle of evaluation.
//!
//! Phases of [`collect`]:
//! 1. count: every edge every live box reports ([`GcPayload::trace`], plus the host's
//!    [`CollectHost::count_node`] / [`CollectHost::extra_edges`]) adds one internal reference to
//!    its target, in the target's scratch word;
//! 2. roots: boxes with `strong > internal`, plus [`CollectHost::extra_roots`];
//! 3. mark: strong edges, guarded edges once their guard is marked, never weak edges, to a
//!    fixpoint with the host's own node kinds ([`CollectHost::mark_step`]) and conditional
//!    edges ([`CollectHost::fixpoint`]);
//! 4. [`CollectHost::weak_pass`], then the garbage (every unmarked box) is held strongly,
//!    reachable holders drop their weak edges into it ([`GcPayload::sweep_weak`]),
//!    [`CollectHost::finalize`] runs and resurrected objects are taken back out;
//! 5. the host evicts the garbage from its side tables, every garbage payload is cleared
//!    ([`GcPayload::clear`]), the garbage is released (refcounting frees it) and the slab is
//!    trimmed.
//!
//! The collector allocates almost nothing: it walks the slab chunks in place, keeps its
//! per-node scratch inside the nodes ([`GcScratch`](crate::heap::GcScratch)), visits edges
//! through a monomorphized [`Visitor`] instead of collecting them, and marks with a stack of raw
//! pointers that steps through large payloads in bounded chunks ([`MARK_STEP`]). On small
//! profiles, excess marks wait in the boxes themselves for a rescan. Only the
//! garbage itself is held across the sweep, so its destructors cannot free a node whose
//! side-table entries are still to be evicted.

// Where nothing is fetched ahead, the ring of `AHEAD` has one place.
#![allow(clippy::modulo_one)]

use crate::heap::{Gc, GcBox, GcPayload, Heap, Scope, Visitor};
#[cfg(feature = "hosted")]
use crate::heap::WeakGc;

pub mod compact;
#[cfg(feature = "hosted")]
pub mod generations;
#[cfg(feature = "hosted")]
pub(crate) mod steps;
#[cfg(not(feature = "hosted"))]
use alloc::collections::BTreeMap as FastMap;
use alloc::vec::Vec;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
#[cfg(feature = "hosted")]
use lumen_common::fasthash::FastMap;

/// Edge positions one mark step visits before yielding, so the pending stack of a million-element
/// array stays small.
pub const MARK_STEP: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Standard => 1024,
    crate::heap::Profile::Embedded => 256,
    crate::heap::Profile::Minimal => compact::TRACE_BATCH,
};

/// Limit the ordinary mark stack on small heaps. Two batches leave room
/// for both keys and values of a table slice. A deferred box is already
/// marked, and its payload will be found by a scan before the weak pass.
const MARK_QUEUE: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Standard => usize::MAX,
    _ => 2 * MARK_STEP,
};

/// Visit a resumable sequence of edge positions. Use iterators with cheap
/// `nth` (such as slices) so later slices do not rescan all earlier values.
/// The sequence may have shrunk or been replaced since the last safe point.
#[inline]
pub fn trace_slice<I: Iterator>(
    values: I,
    from: usize,
    limit: usize,
    visit: impl FnMut(I::Item),
) -> Option<usize> {
    if from == 0 && limit == usize::MAX {
        // Full heap passes have no continuation. Let Chain and FlatMap
        // fold their constituent slices in order without a per-edge
        // dispatch through the resumable iterator.
        values.for_each(visit);
        return None;
    }
    let mut tail = values.skip(from);
    tail.by_ref().take(limit).for_each(visit);
    tail.next().map(|_| from + limit)
}

/// Scratch belongs to the heap, including when a heap changes threads. A global
/// flag would let a collection of another heap forget an interrupted pass.
#[derive(Clone, Copy)]
pub(crate) enum Scratch {
    Clean,
    Dirty,
    Probing(compact::Probe),
    /// The boxes hold what a round of [`steps`] found so far.
    #[cfg(feature = "hosted")]
    Stepping,
}

fn reset_boxes<T: GcPayload>(heap: &Heap<T>) {
    heap.for_each_live(|b| unsafe { (*b).gc_reset() });
}

pub(crate) fn reset_probe<T: GcPayload>(heap: &Heap<T>) {
    match heap.scratch.get() {
        Scratch::Clean => {}
        Scratch::Probing(_) => {
            reset_boxes(heap);
            heap.scratch.set(Scratch::Clean);
        }
        #[cfg(feature = "hosted")]
        Scratch::Stepping => {
            reset_boxes(heap);
            heap.scratch.set(Scratch::Clean);
        }
        // Before absorb, clear the boxes even when host scratch will still
        // need recovery on the next general collection of the source heap.
        Scratch::Dirty => reset_boxes(heap),
    }
}

fn begin<T: GcPayload, H: CollectHost<T>>(heap: &Heap<T>, host: &mut H) {
    match heap.scratch.replace(Scratch::Dirty) {
        Scratch::Clean => {}
        Scratch::Dirty => {
            reset_boxes(heap);
            host.reset_scratch();
        }
        Scratch::Probing(_) => reset_boxes(heap),
        #[cfg(feature = "hosted")]
        Scratch::Stepping => reset_boxes(heap),
    }
}

/// What one collection did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Boxes found reachable.
    pub marked: usize,
    /// Boxes cleared and released.
    pub garbage: usize,
    /// Garbage a finalizer made reachable again (kept).
    pub resurrected: usize,
    /// Garbage the host took over instead of letting it be cleared ([`CollectHost::retain`]).
    pub retained: usize,
}

/// The language side of a collection: side tables, other node kinds, finalizers. Every hook
/// defaults to nothing.
pub trait CollectHost<T: GcPayload> {
    /// Whether [`CollectHost::finalize`] is implemented. A host without finalizers lets the
    /// collector reset node scratch in the same walk that gathers the garbage.
    const FINALIZES: bool = false;
    /// Whether the marker records the first holder of every marked box (a debugging aid; see
    /// [`Marker::parents`]).
    fn record_parents(&self) -> bool {
        false
    }
    /// Clear scratch the host keeps in its own nodes (a previous collection unwound).
    fn reset_scratch(&mut self) {}
    /// Count phase: edges of `node` the payload does not report itself (side tables keyed by
    /// the node, references into the host's own node kinds).
    fn count_node(&mut self, node: &Gc<T>, c: &mut Counter<T>) {
        let _ = (node, c);
    }
    /// Count phase, once after every box: all other internal edges (the host's node kinds,
    /// side tables whose entries are edges of some node).
    fn extra_edges(&mut self, c: &mut Counter<T>) {
        let _ = c;
    }
    /// Roots the strong-count test cannot see (and the host's own nodes with external
    /// holders). Runs after boxes with `strong > internal` are marked.
    fn extra_roots(&mut self, m: &mut Marker<T>) {
        let _ = m;
    }
    /// Mark phase: edges of the marked `node` the payload does not report.
    fn trace_node(&mut self, node: &Gc<T>, m: &mut Marker<T>) {
        let _ = (node, m);
    }
    /// Trace one queued node of the host's own kinds; `false` when none is queued.
    fn mark_step(&mut self, m: &mut Marker<T>) -> bool {
        let _ = m;
        false
    }
    /// Nothing is left to trace: apply conditional edges (host ephemerons). Return whether
    /// anything was marked or queued, which resumes marking.
    fn fixpoint(&mut self, m: &mut Marker<T>) -> bool {
        let _ = m;
        false
    }
    /// Marking is complete ([`Marker::is_marked`] is final): drop host weak references to
    /// unmarked boxes. Values removed here must be held until [`CollectHost::after_drop`]:
    /// the garbage is not held yet.
    fn weak_pass(&mut self, m: &Marker<T>) {
        let _ = m;
    }
    /// Run finalizers of the garbage (held; only when [`CollectHost::FINALIZES`]). Return `true`
    /// if any ran: garbage they made
    /// reachable from outside again is then kept (resurrection recheck). The host must not
    /// start a collection from here, and must not finalize an object twice.
    fn finalize(&mut self, garbage: &[Gc<T>]) -> bool {
        let _ = garbage;
        false
    }
    /// After finalizers: take garbage out of `garbage` to keep it uncleared (the host holds it
    /// from then on, e.g. Python's `gc.garbage` under `DEBUG_SAVEALL`).
    fn retain(&mut self, garbage: &mut Vec<Gc<T>>) {
        let _ = garbage;
    }
    /// Before clearing: evict the garbage from tables that are cheaper to sweep in one pass.
    fn evict_all(&mut self, garbage: &[Gc<T>]) {
        let _ = garbage;
    }
    /// Whether garbage has nothing in the host's tables unless it [says so](GcBox::gc_side), so that a collection in
    /// pieces need not tell of the rest.
    fn knows_only_sides(&self) -> bool {
        false
    }
    /// Evict one garbage object from side tables keyed by its address (right before its
    /// payload is cleared), so an object reusing the address inherits nothing.
    fn evict(&mut self, node: &Gc<T>) {
        let _ = node;
    }
    /// Every garbage payload is cleared; the garbage is still held.
    fn after_clear(&mut self) {}
    /// The garbage was released (and freed unless something still refers to it).
    fn after_drop(&mut self) {}
    /// The collection is over and the slab trimmed.
    fn after_sweep(&mut self, stats: &Stats) {
        let _ = stats;
    }
}

/// The host with no side tables, node kinds or finalizers.
pub struct NoHost;

impl<T: GcPayload> CollectHost<T> for NoHost {}

/// The count phase's visitor: every counted edge adds an internal reference to its target, if the
/// collection is over that one.
pub struct Counter<T> {
    scope: Scope,
    /// Join the targets with a candidate instead of counting.
    #[cfg(feature = "hosted")]
    join: Option<Joining<T>>,
    _p: PhantomData<T>,
}

/// Candidates that refer to each other, directly or through others: disjoint sets of indices, each
/// also a ring.
#[cfg(feature = "hosted")]
#[derive(Default)]
struct Join {
    parent: Vec<u32>,
    next: Vec<u32>,
}

#[cfg(feature = "hosted")]
impl Join {
    const fn new() -> Join {
        Join { parent: Vec::new(), next: Vec::new() }
    }

    /// Every one of `n` candidates by itself.
    fn start(&mut self, n: usize) {
        self.parent = (0..n as u32).collect();
        self.next = self.parent.clone();
    }

    fn clear(&mut self) {
        *self = Join::new();
    }

    fn root(&mut self, i: usize) -> usize {
        let mut i = i as u32;
        while self.parent[i as usize] != i {
            let up = self.parent[self.parent[i as usize] as usize];
            self.parent[i as usize] = up;
            i = up;
        }
        i as usize
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        if a != b {
            self.parent[b] = a as u32;
            self.next.swap(a, b);
        }
    }

    /// Join candidate `a` with `target`, if that is one.
    #[inline(always)]
    fn join_box<T: GcPayload>(&mut self, a: usize, target: &GcBox<T>) {
        // A payload moved to another box took its number along: any number will do then.
        if let Some(b) = (target.gc_refs() as usize).checked_sub(1).filter(|&n| n < self.next.len()) {
            self.join(a, b);
        }
    }

    /// Visit the group of `i`, unless that was done. Nothing is joined any more.
    fn take(&mut self, i: usize, mut f: impl FnMut(usize)) {
        const TAKEN: u32 = u32::MAX;
        if self.parent[i] == TAKEN {
            return;
        }
        let mut k = i;
        loop {
            self.parent[k] = TAKEN;
            f(k);
            k = self.next[k] as usize;
            if k == i {
                return;
            }
        }
    }
}

/// Joins what candidate `with` refers to with it.
#[cfg(feature = "hosted")]
struct Joining<T> {
    groups: Join,
    with: usize,
    soon: Soon<T>,
    /// The candidates that refer to those in `soon`.
    from: [usize; AHEAD],
}

#[cfg(feature = "hosted")]
impl<T: GcPayload> Joining<T> {
    #[inline(always)]
    fn edge(&mut self, target: &GcBox<T>) {
        let from = if AHEAD == 1 { self.with } else { core::mem::replace(&mut self.from[self.soon.at % AHEAD], self.with) };
        if let Some(p) = self.soon.put(target) {
            // SAFETY: nothing is released while boxes wait.
            self.groups.join_box(from, unsafe { &*p });
        }
    }

    fn end(mut self) -> Join {
        let at = self.soon.at;
        for (k, &p) in self.soon.next.iter().enumerate().filter(|_| at != 0) {
            if !p.is_null() {
                // SAFETY: as in `edge`.
                self.groups.join_box(self.from[k], unsafe { &*p });
            }
        }
        self.groups
    }
}

impl<T: GcPayload> Counter<T> {
    fn new(scope: Scope) -> Counter<T> {
        Counter {
            scope,
            #[cfg(feature = "hosted")]
            join: None,
            _p: PhantomData,
        }
    }

    /// Join the candidates in `groups` that refer to each other. The boxes hold their own number.
    #[cfg(feature = "hosted")]
    fn joining(groups: Join) -> Counter<T> {
        Counter { scope: Scope::All, join: Some(Joining { groups, with: 0, soon: Soon::new(), from: [0; AHEAD] }), _p: PhantomData }
    }

    /// The next edges are those of candidate `k`.
    #[cfg(feature = "hosted")]
    fn join_with(&mut self, k: usize) {
        self.join.as_mut().expect("joins").with = k;
    }

    #[cfg(feature = "hosted")]
    fn joined(self) -> Join {
        self.join.map(Joining::end).unwrap_or_default()
    }

    /// Count one internal reference to `target`.
    #[inline(always)]
    pub fn edge(&mut self, target: &GcBox<T>) {
        #[cfg(feature = "hosted")]
        if let Some(join) = &mut self.join {
            return join.edge(target);
        }
        if target.gc_within(self.scope) {
            target.gc_add_ref();
        }
    }
}

impl<T: GcPayload> Visitor<T> for Counter<T> {
    #[inline(always)]
    fn strong(&mut self, target: &GcBox<T>) {
        self.edge(target);
    }
    #[inline(always)]
    fn weak(&mut self, target: &GcBox<T>) {
        self.edge(target);
    }
    #[inline(always)]
    fn guarded(&mut self, target: &GcBox<T>, _guard: &GcBox<T>) {
        self.edge(target);
    }
    #[inline(always)]
    fn reach(&mut self, target: &GcBox<T>) {
        #[cfg(feature = "hosted")]
        if self.join.is_some() {
            self.edge(target);
        }
        let _ = target;
    }
}

/// Boxes whose turn comes a little later, when they are in the cache: what an edge leads to may be anywhere.
struct Soon<T> {
    next: [*const GcBox<T>; AHEAD],
    at: usize,
}

const AHEAD: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Standard if cfg!(target_arch = "x86_64") => 16,
    _ => 1,
};

impl<T: GcPayload> Soon<T> {
    const fn new() -> Soon<T> {
        Soon { next: [core::ptr::null(); AHEAD], at: 0 }
    }

    /// `target` waits. Returns the one whose turn it is.
    #[inline(always)]
    fn put(&mut self, target: &GcBox<T>) -> Option<*const GcBox<T>> {
        if AHEAD == 1 {
            return Some(target);
        }
        #[cfg(feature = "hosted")]
        crate::heap::fetch_at(target);
        let first = core::mem::replace(&mut self.next[self.at % AHEAD], target);
        self.at = self.at.wrapping_add(1);
        (!first.is_null()).then_some(first)
    }

    /// Take out all that wait.
    #[inline]
    fn rest(&mut self) -> impl Iterator<Item = *const GcBox<T>> {
        let at = core::mem::take(&mut self.at);
        let next = core::mem::replace(&mut self.next, [core::ptr::null(); AHEAD]);
        (0..if at == 0 { 0 } else { AHEAD }).map(move |k| next[(at + k) % AHEAD]).filter(|p| !p.is_null())
    }
}

/// What [`Counter`] does for the edges that payloads tell, when it joins nothing: of the boxes within [`Scope::Young`]
/// if `YOUNG`, else within `scope`. The counts are right once it has [ended](Tally::end).
struct Tally<T: GcPayload, const YOUNG: bool> {
    scope: Scope,
    soon: Soon<T>,
}

impl<T: GcPayload, const YOUNG: bool> Tally<T, YOUNG> {
    fn new(scope: Scope) -> Self {
        #[cfg(feature = "hosted")]
        debug_assert_eq!(YOUNG, matches!(scope, Scope::Young));
        Tally { scope, soon: Soon::new() }
    }

    fn end(mut self) {
        // SAFETY: nothing was released since they were put there.
        self.soon.rest().for_each(|p| Self::count(unsafe { &*p }, self.scope));
    }

    #[inline(always)]
    fn count(target: &GcBox<T>, scope: Scope) {
        #[cfg(feature = "hosted")]
        let scope = if YOUNG { Scope::Young } else { scope };
        if target.gc_within(scope) {
            target.gc_add_ref();
        }
    }
}

impl<T: GcPayload, const YOUNG: bool> Visitor<T> for Tally<T, YOUNG> {
    #[inline(always)]
    fn strong(&mut self, target: &GcBox<T>) {
        if let Some(p) = self.soon.put(target) {
            // SAFETY: as in `end`.
            Self::count(unsafe { &*p }, self.scope);
        }
    }
    #[inline(always)]
    fn weak(&mut self, target: &GcBox<T>) {
        self.strong(target);
    }
    #[inline(always)]
    fn guarded(&mut self, target: &GcBox<T>, _guard: &GcBox<T>) {
        self.strong(target);
    }
    #[inline(always)]
    fn reach(&mut self, _target: &GcBox<T>) {}
}

/// A trial cannot reclaim a guard outside its scope.
#[inline]
fn live_in_trial<T: GcPayload>(node: &GcBox<T>, scope: Scope) -> bool {
    !node.gc_within(scope) || node.gc_marked()
}

/// The mark phase's visitor and work list.
pub struct Marker<T: GcPayload> {
    objects: Vec<*const GcBox<T>>,
    /// Boxes to mark, found while tracing. None waits once [`drain_some`] is done.
    soon: Soon<T>,
    queue_limit: usize,
    deferred: usize,
    /// Paused trace, resume position and whether a weak sweep is already
    /// scheduled for this holder. A wide weak table is swept only once.
    wide: Vec<(*const GcBox<T>, usize, bool)>,
    /// Guarded edges whose guard was not marked when they were traced: `(guard, target)`.
    pending: Vec<(*const GcBox<T>, *const GcBox<T>)>,
    /// Reachable boxes that reported a weak or guarded edge (they sweep their weak edges).
    weak_holders: Vec<*const GcBox<T>>,
    /// The box being traced, and whether it is already in `weak_holders`.
    holder: *const GcBox<T>,
    holder_noted: bool,
    marked: usize,
    parents: Option<FastMap<usize, usize>>,
    /// Boxes outside it count as reachable and are never traced.
    scope: Scope,
    /// The marks are those of an estimate (see [`Marker::is_estimate`]). The program runs while it is
    /// under way, so the boxes in its lists may die. It holds their slots.
    estimate: bool,
}

impl<T: GcPayload> Marker<T> {
    fn new(record_parents: bool, scope: Scope) -> Marker<T> {
        Marker {
            scope,
            estimate: false,
            objects: Vec::new(),
            soon: Soon::new(),
            // Parent diagnostics rely on the whole newly queued range.
            queue_limit: if record_parents {
                usize::MAX
            } else {
                MARK_QUEUE
            },
            deferred: 0,
            wide: Vec::new(),
            pending: Vec::new(),
            weak_holders: Vec::new(),
            holder: core::ptr::null(),
            holder_noted: false,
            marked: 0,
            parents: record_parents.then(FastMap::default),
        }
    }

    #[cfg(feature = "hosted")]
    fn estimate() -> Marker<T> {
        Marker { estimate: true, queue_limit: usize::MAX, ..Marker::new(false, Scope::Old) }
    }

    /// Whether the marks only tell what to look at more closely. A box with weak edges of the
    /// language's own is then reported with [`Marker::note_weak_holder`], and nothing else is done
    /// about them.
    pub fn is_estimate(&self) -> bool {
        self.estimate
    }

    /// Let go of the slots that an estimate holds.
    #[cfg(feature = "hosted")]
    fn release(self) {
        debug_assert!(self.estimate);
        let wide = self.wide.into_iter().map(|w| w.0);
        for p in self.objects.into_iter().chain(wide).chain(self.weak_holders) {
            // SAFETY: it was held when it was put there.
            drop(unsafe { WeakGc::held(p) });
        }
    }

    /// The boxes of an estimate that have weak edges.
    #[cfg(feature = "hosted")]
    fn take_weak_holders(&mut self) -> impl Iterator<Item = WeakGc<T>> + '_ {
        debug_assert!(self.estimate);
        // SAFETY: as in `release`.
        self.weak_holders.drain(..).map(|p| unsafe { WeakGc::held(p) })
    }

    /// The box being traced has weak edges that its payload does not report.
    pub fn note_weak_holder(&mut self) {
        self.note_holder();
    }

    /// Mark `target` reachable (queued for tracing if it was not).
    #[inline]
    pub fn mark(&mut self, target: &GcBox<T>) {
        if !target.gc_within(self.scope) {
            return;
        }
        if !target.gc_marked() {
            self.marked += 1;
            if MARK_QUEUE != usize::MAX && self.objects.len() == self.queue_limit {
                target.gc_defer_mark();
                self.deferred += 1;
            } else {
                target.gc_set_mark();
                #[cfg(feature = "hosted")]
                if self.estimate {
                    target.hold_slot();
                }
                self.objects.push(target);
            }
        }
    }

    /// [`Marker::mark`] of a box that was found while tracing, a little later.
    #[inline(always)]
    fn mark_soon(&mut self, target: &GcBox<T>) {
        if self.parents.is_some() {
            return self.mark(target);
        }
        if let Some(p) = self.soon.put(target) {
            // SAFETY: nothing is released while boxes wait.
            self.mark(unsafe { &*p });
        }
    }

    /// Mark the boxes that wait for it.
    fn mark_waiting(&mut self) {
        // SAFETY: as in `mark_soon`.
        self.soon.rest().for_each(|p| self.mark(unsafe { &*p }));
    }

    /// Whether `b` is known reachable: marked, or none of those that the collection is over.
    #[inline]
    pub fn is_marked(&self, b: &GcBox<T>) -> bool {
        live_in_trial(b, self.scope)
    }

    /// Boxes marked so far.
    pub fn marked(&self) -> usize {
        self.marked
    }

    /// Whether boxes are queued for tracing.
    pub fn has_work(&self) -> bool {
        !self.objects.is_empty() || !self.wide.is_empty() || self.deferred != 0
    }

    /// Length of the queue, for [`Marker::note_parents_since`].
    pub fn queued(&self) -> usize {
        self.objects.len()
    }

    /// Record `parent` as the first holder of the boxes queued since the queue was `from` long
    /// (when parents are recorded).
    pub fn note_parents_since(&mut self, from: usize, parent: usize) {
        if let Some(parents) = &mut self.parents {
            for c in &self.objects[from.min(self.objects.len())..] {
                parents.entry(*c as usize).or_insert(parent);
            }
        }
    }

    /// First holders recorded so far, by box (or host node) address, when the host asked for
    /// them ([`CollectHost::record_parents`]).
    pub fn parents(&self) -> Option<&FastMap<usize, usize>> {
        self.parents.as_ref()
    }

    /// [`Marker::parents`], for the host to add its own nodes' entries.
    pub fn parents_mut(&mut self) -> Option<&mut FastMap<usize, usize>> {
        self.parents.as_mut()
    }

    #[inline]
    fn note_holder(&mut self) {
        if !self.holder_noted && !self.holder.is_null() {
            self.holder_noted = true;
            #[cfg(feature = "hosted")]
            if self.estimate {
                // SAFETY: the box being traced.
                unsafe { (*self.holder).hold_slot() };
            }
            self.weak_holders.push(self.holder);
        }
    }

    /// Mark the targets of pending guarded edges whose guard is now marked. Returns whether
    /// any was.
    fn resolve_pending(&mut self) -> bool {
        let before = self.marked;
        let mut pending = core::mem::take(&mut self.pending);
        pending.retain(|&(guard, target)| unsafe {
            if self.is_marked(&*guard) {
                self.mark(&*target);
                false
            } else {
                true
            }
        });
        self.pending = pending;
        self.marked != before
    }
}

impl<T: GcPayload> Visitor<T> for Marker<T> {
    #[inline(always)]
    fn strong(&mut self, target: &GcBox<T>) {
        self.mark_soon(target);
    }
    #[inline]
    fn weak(&mut self, _target: &GcBox<T>) {
        self.note_holder();
    }
    #[inline]
    fn guarded(&mut self, target: &GcBox<T>, guard: &GcBox<T>) {
        self.note_holder();
        self.mark_waiting();
        if self.is_marked(guard) {
            self.mark(target);
        } else if !self.estimate && !self.is_marked(target) {
            self.pending.push((guard, target));
        }
    }
    #[inline(always)]
    fn reach(&mut self, target: &GcBox<T>) {
        self.mark_soon(target);
    }
}

/// The resurrection recheck's counter: only references into the garbage (unmarked boxes, of the
/// set in a set collection).
struct GarbageCounter<T> {
    scope: Scope,
    _p: PhantomData<T>,
}

impl<T: GcPayload> GarbageCounter<T> {
    #[inline]
    fn edge(&mut self, target: &GcBox<T>) {
        if !live_in_trial(target, self.scope) {
            target.gc_add_ref();
        }
    }
}

impl<T: GcPayload> Visitor<T> for GarbageCounter<T> {
    fn strong(&mut self, target: &GcBox<T>) {
        self.edge(target);
    }
    fn weak(&mut self, target: &GcBox<T>) {
        self.edge(target);
    }
    fn guarded(&mut self, target: &GcBox<T>, _guard: &GcBox<T>) {
        self.edge(target);
    }
    fn reach(&mut self, _target: &GcBox<T>) {}
}

/// A borrowed handle to a live box (never dropped).
///
/// # Safety
/// `p` is a live box that stays alive while the handle is used.
#[inline(always)]
unsafe fn view<T: GcPayload>(p: *const GcBox<T>) -> ManuallyDrop<Gc<T>> {
    ManuallyDrop::new(Gc::from_raw(p))
}

/// Trace one queued box from `from`, re-queueing it where a long payload stopped.
fn trace_step<T: GcPayload, H: CollectHost<T>>(
    host: &mut H,
    m: &mut Marker<T>,
    p: *const GcBox<T>,
    from: usize,
    noted: bool,
) {
    #[cfg(feature = "hosted")]
    let held = if m.estimate {
        // SAFETY: `mark` held it.
        let held = unsafe { WeakGc::held(p) };
        if held.strong_count() == 0 {
            return;
        }
        Some(held)
    } else {
        None
    };
    let queued = m.queued();
    m.holder = p;
    m.holder_noted = noted;
    // SAFETY: a marked box is alive and nothing is released during marking.
    let node = unsafe { view(p) };
    let next = node.trace(from, MARK_STEP, m);
    if from == 0 {
        host.trace_node(&node, m);
    }
    if let Some(next) = next {
        m.wide.push((p, next, m.holder_noted));
    }
    m.holder = core::ptr::null();
    m.note_parents_since(queued, p as usize);
    #[cfg(feature = "hosted")]
    if next.is_some() {
        core::mem::forget(held);
    }
}

fn drain<T: GcPayload, H: CollectHost<T>>(host: &mut H, m: &mut Marker<T>) {
    drain_some(host, m, usize::MAX);
}

/// Trace queued boxes, `most` at most. Returns how many.
fn drain_some<T: GcPayload, H: CollectHost<T>>(host: &mut H, m: &mut Marker<T>, most: usize) -> usize {
    let mut n = 0;
    while n < most {
        if let Some(p) = m.objects.pop() {
            trace_step(host, m, p, 0, false);
        } else if let Some((p, from, noted)) = m.wide.pop() {
            trace_step(host, m, p, from, noted);
        } else {
            m.mark_waiting();
            if m.objects.is_empty() {
                break;
            }
            continue;
        }
        n += 1;
    }
    m.mark_waiting();
    n
}

/// A full queue leaves a bit on the target. Trace it exactly once, including
/// the host's edges. Batch short traces and drain their descendants when
/// the stack reaches half its capacity or a wide trace needs resuming.
/// New overflow behind the cursor is picked up by the next pass.
fn trace_deferred<T: GcPayload, H: CollectHost<T>>(
    heap: &Heap<T>,
    set: Option<impl Iterator<Item = *const GcBox<T>>>,
    host: &mut H,
    m: &mut Marker<T>,
) {
    let mut found = false;
    let mut visit = |node: &Gc<T>| {
        if node.gc_take_deferred() {
            found = true;
            m.deferred -= 1;
            trace_step(host, m, Gc::as_ptr(node), 0, false);
            if !m.wide.is_empty() || m.objects.len() >= MARK_STEP {
                drain(host, m);
            }
        }
    };
    match set {
        // SAFETY: nothing is released during marking.
        Some(nodes) => nodes.for_each(|p| visit(&*unsafe { view(p) })),
        None => heap.for_each_live_gc(&mut visit),
    }
    assert!(found, "a deferred GC edge left the heap");
}

/// Mark until nothing is left: the box queue, the host's own nodes, pending guarded edges and
/// the host's conditional edges, to a fixpoint.
fn mark_all<T: GcPayload, H: CollectHost<T>>(
    heap: &Heap<T>,
    set: Option<impl Iterator<Item = *const GcBox<T>> + Clone>,
    host: &mut H,
    m: &mut Marker<T>,
) {
    loop {
        drain(host, m);
        if MARK_QUEUE != usize::MAX && m.deferred != 0 {
            trace_deferred(heap, set.clone(), host, m);
            continue;
        }
        if host.mark_step(m) {
            continue;
        }
        if !m.pending.is_empty() && m.resolve_pending() {
            continue;
        }
        if host.fixpoint(m) {
            continue;
        }
        break;
    }
}

/// Collect the cycles of `heap`. See the module docs for the phases.
pub fn collect<T: GcPayload, H: CollectHost<T>>(heap: &Heap<T>, host: &mut H) -> Stats {
    #[cfg(feature = "hosted")]
    heap.settle();
    begin(heap, host);

    // Count references between heap nodes.
    let mut counter = Counter::new(Scope::All);
    heap.for_each_live_gc(|node| {
        node.trace(0, usize::MAX, &mut counter);
        host.count_node(node, &mut counter);
    });
    host.extra_edges(&mut counter);

    // Roots: nodes with a reference from outside the heap graph.
    let mut m = Marker::new(host.record_parents(), Scope::All);
    heap.for_each_live(|b| {
        // SAFETY: a live box of this heap.
        let b = unsafe { &*b };
        if b.strong() > b.gc_refs() {
            m.mark(b);
        }
    });
    host.extra_roots(&mut m);

    mark_all(heap, None::<core::iter::Empty<*const GcBox<T>>>, host, &mut m);
    host.weak_pass(&m);
    let marked = m.marked;
    let weak_holders = core::mem::take(&mut m.weak_holders);
    drop(m);

    // Hold the garbage strongly. Unless weak edges are to be swept or finalizers may run (both
    // need the marks), the same walk resets every node's scratch for the next collection.
    let mut garbage: Vec<Gc<T>> =
        Vec::with_capacity((heap.live_objects().max(0) as usize).saturating_sub(marked));
    let keep_marks = !weak_holders.is_empty() || H::FINALIZES;
    heap.for_each_live_gc(|node| {
        if !node.gc_marked() {
            garbage.push((*node).clone());
        }
        if !keep_marks {
            node.gc_reset();
        }
    });
    let mut stats = Stats {
        marked,
        ..Stats::default()
    };
    if keep_marks {
        after_marks(weak_holders, Scope::All, &mut garbage, host, &mut stats);
        heap.for_each_live(|b| unsafe { (*b).gc_reset() });
    }
    #[cfg(feature = "hosted")]
    heap.slab.take_young(|_| {});
    sweep(heap, host, garbage, &mut stats);
    heap.trim_after_collection();
    #[cfg(feature = "hosted")]
    heap.looked_at_all();
    host.after_sweep(&stats);
    stats
}

/// The end of a collection, with node scratch reset: the host may keep some garbage
/// ([`CollectHost::retain`]); the rest is cleared to break its cycles, and once `garbage` drops,
/// refcounts reach zero and the slots are freed.
fn sweep<T: GcPayload, H: CollectHost<T>>(
    heap: &Heap<T>,
    host: &mut H,
    mut garbage: Vec<Gc<T>>,
    stats: &mut Stats,
) {
    let before = garbage.len();
    host.retain(&mut garbage);
    stats.retained = before - garbage.len();
    stats.garbage = garbage.len();
    host.evict_all(&garbage);
    for node in &garbage {
        host.evict(node);
        T::clear_box(node);
    }
    host.after_clear();
    heap.scratch.set(Scratch::Clean);
    drop(garbage);
    host.after_drop();
}

/// Collect the cycles among the boxes of `set` only (a generation of
/// the generational collector): references from boxes outside the set count as external, so
/// everything outside is treated as reachable and is never traced, and the work is proportional
/// to the set. On return `set` holds the survivors (reachable, resurrected) in their original
/// order; the garbage was cleared and released. The heap is not trimmed (that walks every chunk).
///
/// Weak and guarded edges are only seen on holders in the set: a payload whose boxes outside a
/// set hold weak edges into it needs whole-heap collections ([`collect`]).
pub fn collect_set<T: GcPayload, H: CollectHost<T>>(
    heap: &Heap<T>,
    set: &mut Vec<Gc<T>>,
    host: &mut H,
) -> Stats {
    begin(heap, host);
    let (mut stats, garbage) = examine(heap, set, host);
    sweep(heap, host, garbage, &mut stats);
    host.after_sweep(&stats);
    stats
}

/// Tell the garbage among the boxes of `set`, which keeps the others. Only the scratch of these boxes
/// is used, and it is reset at the end.
fn examine<T: GcPayload, H: CollectHost<T>>(
    heap: &Heap<T>,
    set: &mut Vec<Gc<T>>,
    host: &mut H,
) -> (Stats, Vec<Gc<T>>) {
    for node in set.iter() {
        node.gc_enter_set();
    }
    let mut among = Among::<T, H, false>::new(Scope::Set, host);
    // SAFETY: `set` holds them.
    set.iter().for_each(|node| unsafe { among.from(Gc::as_ptr(node)) });
    among.end();
    let (marked, weak_holders) = mark_held(heap, set.iter().map(Gc::as_ptr), Scope::Set, 1, host);
    let (live, mut garbage) = split_by_mark(core::mem::take(set), marked);
    *set = live;
    let mut stats = Stats {
        marked,
        ..Stats::default()
    };
    set.extend(after_marks(weak_holders, Scope::Set, &mut garbage, host, &mut stats));
    for node in set.iter().chain(garbage.iter()) {
        node.gc_reset();
    }
    (stats, garbage)
}

/// Counts the references between the boxes of a scope, [`Scope::Young`] if `YOUNG`, whose scratch is reset.
///
/// Nothing is released here, nor by [`mark_held`]: a box stays what it is told to be until the caller does something
/// else.
struct Among<'a, T: GcPayload, H, const YOUNG: bool> {
    counter: Counter<T>,
    tally: Tally<T, YOUNG>,
    host: &'a mut H,
}

impl<'a, T: GcPayload, H: CollectHost<T>, const YOUNG: bool> Among<'a, T, H, YOUNG> {
    fn new(scope: Scope, host: &'a mut H) -> Self {
        Among { counter: Counter::new(scope), tally: Tally::new(scope), host }
    }

    /// The references that the box at `p` has. Each of the scope is given once.
    ///
    /// # Safety
    /// A live box.
    #[inline(always)]
    unsafe fn from(&mut self, p: *const GcBox<T>) {
        let node = view(p);
        node.trace(0, usize::MAX, &mut self.tally);
        self.host.count_node(&node, &mut self.counter);
    }

    fn end(mut self) {
        self.tally.end();
        self.host.extra_edges(&mut self.counter);
    }
}

/// Mark what is reachable from outside among the boxes of `scope`, which `set` goes through once the references
/// between them are counted. The caller has `held` references of its own to each. Returns how many are marked,
/// and those of them with weak edges.
#[inline(always)]
fn mark_held<T: GcPayload, H: CollectHost<T>>(
    heap: &Heap<T>,
    set: impl Iterator<Item = *const GcBox<T>> + Clone,
    scope: Scope,
    held: u32,
    host: &mut H,
) -> (usize, Vec<*const GcBox<T>>) {
    let mut m = Marker::new(host.record_parents(), scope);
    for p in set.clone() {
        // SAFETY: a live box.
        let node = unsafe { &*p };
        if node.strong() - held > node.gc_refs() {
            m.mark(node);
        }
    }
    host.extra_roots(&mut m);

    mark_all(heap, Some(set), host, &mut m);
    host.weak_pass(&m);
    (m.marked, core::mem::take(&mut m.weak_holders))
}

/// What needs the marks of a collection: weak edges to its garbage go, and finalizers run. Takes out of
/// the garbage and returns what these made reachable again.
fn after_marks<T: GcPayload, H: CollectHost<T>>(
    weak_holders: Vec<*const GcBox<T>>,
    scope: Scope,
    garbage: &mut Vec<Gc<T>>,
    host: &mut H,
    stats: &mut Stats,
) -> Vec<Gc<T>> {
    for h in weak_holders {
        // SAFETY: a weak holder was marked, so it is alive (and held by its holders).
        let holder = unsafe { view(h) };
        T::sweep_weak_box(&holder, |target| !live_in_trial(target, scope));
    }
    if !H::FINALIZES || garbage.is_empty() || !host.finalize(garbage) {
        return Vec::new();
    }
    let back = recheck(garbage, scope != Scope::All);
    stats.resurrected = back.len();
    back
}

/// The end of a collection whose garbage is emptied later: to the language it is gone now. Nothing but
/// the garbage itself refers to it any more.
#[cfg(feature = "hosted")]
fn condemn<T: GcPayload, H: CollectHost<T>>(host: &mut H, garbage: &mut Vec<Gc<T>>, stats: &mut Stats) {
    let before = garbage.len();
    host.retain(garbage);
    stats.retained = before - garbage.len();
    stats.garbage = garbage.len();
    host.evict_all(garbage);
    for node in garbage.iter() {
        host.evict(node);
        node.gc_condemn();
    }
    host.after_clear();
    host.after_drop();
}

/// Preserve the order of both groups. Move the smaller group into a new
/// allocation and compact the larger in place. A generation with no garbage
/// needs no second vector of live handles. The count is only a capacity hint:
/// finalizers can create new objects outside the original set.
fn split_by_mark<T: GcPayload>(mut set: Vec<Gc<T>>, marked: usize) -> (Vec<Gc<T>>, Vec<Gc<T>>) {
    let dead = set.len().saturating_sub(marked);
    let take_marked = marked < dead;
    let mut out = Vec::with_capacity(marked.min(dead));
    out.extend(set.extract_if(.., |node| node.gc_marked() == take_marked));
    if take_marked {
        (out, set)
    } else {
        (set, out)
    }
}

/// After finalizers ran: keep the garbage that is reachable from outside the garbage again.
/// Counts references among the garbage (payload edges only), roots every garbage box whose
/// strong count exceeds them plus the collector's own hold, marks from those roots, and takes
/// the marked boxes out of `garbage`. Returns the boxes taken out.
fn recheck<T: GcPayload>(garbage: &mut Vec<Gc<T>>, scoped: bool) -> Vec<Gc<T>> {
    for g in garbage.iter() {
        if scoped {
            g.gc_enter_set();
        } else {
            g.gc_reset();
        }
    }
    let scope = if scoped { Scope::Set } else { Scope::All };
    let mut counter = GarbageCounter {
        scope,
        _p: PhantomData,
    };
    for g in garbage.iter() {
        g.trace(0, usize::MAX, &mut counter);
    }
    let mut m = Marker::new(false, scope);
    // A finalizer can allocate nodes outside the original candidate list.
    // The resurrection walk has no closed set to rescan for deferred marks.
    m.queue_limit = usize::MAX;
    for g in garbage.iter() {
        if g.strong() - 1 > g.gc_refs() {
            m.mark(g);
        }
    }
    loop {
        if let Some(p) = m.objects.pop() {
            // SAFETY: held garbage or a box reachable from it, alive while `garbage` is held.
            let node = unsafe { view(p) };
            let mut from = 0;
            while let Some(next) = node.trace(from, MARK_STEP, &mut m) {
                from = next;
            }
            if m.objects.is_empty() {
                m.mark_waiting();
            }
            continue;
        }
        if !m.pending.is_empty() && m.resolve_pending() {
            continue;
        }
        break;
    }
    let marked = m.marked;
    drop(m);
    let (back, rest) = split_by_mark(core::mem::take(garbage), marked);
    *garbage = rest;
    back
}

#[cfg(test)]
mod plain;
#[cfg(test)]
mod tests;
