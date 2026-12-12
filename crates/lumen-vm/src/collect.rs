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
//! pointers that steps through large payloads in bounded chunks ([`MARK_STEP`]). Only the
//! garbage itself is held across the sweep, so its destructors cannot free a node whose
//! side-table entries are still to be evicted.

use crate::heap::{Gc, GcBox, GcPayload, Heap, Visitor};
use lumen_common::fasthash::FastMap;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};

/// Edge positions one mark step visits before yielding, so the pending stack of a million-element
/// array stays small.
pub const MARK_STEP: usize = 1024;

/// Set while a collection runs: one that unwound leaves node scratch dirty, which the next
/// collection (on any thread) clears before trusting it.
static IN_COLLECTION: AtomicBool = AtomicBool::new(false);

/// What one collection did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Boxes found reachable.
    pub marked: usize,
    /// Boxes cleared and released.
    pub garbage: usize,
    /// Garbage a finalizer made reachable again (kept).
    pub resurrected: usize,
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
    /// Before clearing: evict the garbage from tables that are cheaper to sweep in one pass.
    fn evict_all(&mut self, garbage: &[Gc<T>]) {
        let _ = garbage;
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

/// The count phase's visitor: every counted edge adds an internal reference to its target.
pub struct Counter<T>(PhantomData<T>);

impl<T: GcPayload> Counter<T> {
    /// Count one internal reference to `target`.
    #[inline(always)]
    pub fn edge(&mut self, target: &GcBox<T>) {
        target.gc_add_ref();
    }
}

impl<T: GcPayload> Visitor<T> for Counter<T> {
    #[inline(always)]
    fn strong(&mut self, target: &GcBox<T>) {
        target.gc_add_ref();
    }
    #[inline(always)]
    fn weak(&mut self, target: &GcBox<T>) {
        target.gc_add_ref();
    }
    #[inline(always)]
    fn guarded(&mut self, target: &GcBox<T>, _guard: &GcBox<T>) {
        target.gc_add_ref();
    }
    #[inline(always)]
    fn reach(&mut self, _target: &GcBox<T>) {}
}

/// The mark phase's visitor and work list.
pub struct Marker<T: GcPayload> {
    objects: Vec<*const GcBox<T>>,
    /// Boxes whose trace stopped at a position to resume from.
    wide: Vec<(*const GcBox<T>, usize)>,
    /// Guarded edges whose guard was not marked when they were traced: `(guard, target)`.
    pending: Vec<(*const GcBox<T>, *const GcBox<T>)>,
    /// Reachable boxes that reported a weak or guarded edge (they sweep their weak edges).
    weak_holders: Vec<*const GcBox<T>>,
    /// The box being traced, and whether it is already in `weak_holders`.
    holder: *const GcBox<T>,
    holder_noted: bool,
    marked: usize,
    parents: Option<FastMap<usize, usize>>,
}

impl<T: GcPayload> Marker<T> {
    fn new(record_parents: bool) -> Marker<T> {
        Marker {
            objects: Vec::new(),
            wide: Vec::new(),
            pending: Vec::new(),
            weak_holders: Vec::new(),
            holder: std::ptr::null(),
            holder_noted: false,
            marked: 0,
            parents: record_parents.then(FastMap::default),
        }
    }

    /// Mark `target` reachable (queued for tracing if it was not).
    #[inline]
    pub fn mark(&mut self, target: &GcBox<T>) {
        if !target.gc_marked() {
            target.gc_set_mark();
            self.marked += 1;
            self.objects.push(target);
        }
    }

    #[inline]
    pub fn is_marked(&self, b: &GcBox<T>) -> bool {
        b.gc_marked()
    }

    /// Boxes marked so far.
    pub fn marked(&self) -> usize {
        self.marked
    }

    /// Whether boxes are queued for tracing.
    pub fn has_work(&self) -> bool {
        !self.objects.is_empty() || !self.wide.is_empty()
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
            self.weak_holders.push(self.holder);
        }
    }

    #[inline]
    fn set_holder(&mut self, p: *const GcBox<T>) {
        self.holder = p;
        self.holder_noted = false;
    }

    /// Mark the targets of pending guarded edges whose guard is now marked. Returns whether
    /// any was.
    fn resolve_pending(&mut self) -> bool {
        let before = self.marked;
        let mut pending = std::mem::take(&mut self.pending);
        pending.retain(|&(guard, target)| unsafe {
            if (*guard).gc_marked() {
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
        self.mark(target);
    }
    #[inline]
    fn weak(&mut self, _target: &GcBox<T>) {
        self.note_holder();
    }
    #[inline]
    fn guarded(&mut self, target: &GcBox<T>, guard: &GcBox<T>) {
        self.note_holder();
        if guard.gc_marked() {
            self.mark(target);
        } else if !target.gc_marked() {
            self.pending.push((guard, target));
        }
    }
    #[inline(always)]
    fn reach(&mut self, target: &GcBox<T>) {
        self.mark(target);
    }
}

/// The resurrection recheck's counter: only references into the garbage (unmarked boxes).
struct GarbageCounter<T>(PhantomData<T>);

impl<T: GcPayload> GarbageCounter<T> {
    #[inline]
    fn edge(&mut self, target: &GcBox<T>) {
        if !target.gc_marked() {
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
) {
    let queued = m.queued();
    m.set_holder(p);
    // SAFETY: a marked box is alive and nothing is released during marking.
    let node = unsafe { view(p) };
    let next = T::trace(&node.borrow(), from, MARK_STEP, m);
    if let Some(next) = next {
        m.wide.push((p, next));
    }
    if from == 0 {
        host.trace_node(&node, m);
    }
    m.set_holder(std::ptr::null());
    m.note_parents_since(queued, p as usize);
}

/// Mark until nothing is left: the box queue, the host's own nodes, pending guarded edges and
/// the host's conditional edges, to a fixpoint.
fn mark_all<T: GcPayload, H: CollectHost<T>>(host: &mut H, m: &mut Marker<T>) {
    loop {
        if let Some(p) = m.objects.pop() {
            trace_step(host, m, p, 0);
            continue;
        }
        if let Some((p, from)) = m.wide.pop() {
            trace_step(host, m, p, from);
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
    // The scratch of every node is zero here: collections and allocation leave it so.
    if IN_COLLECTION.swap(true, Ordering::Relaxed) {
        heap.for_each_live(|b| unsafe { (*b).gc_reset() });
        host.reset_scratch();
    }

    // Count references between heap nodes.
    let mut counter = Counter(PhantomData);
    heap.for_each_live_gc(|node| {
        T::trace(&node.borrow(), 0, usize::MAX, &mut counter);
        host.count_node(node, &mut counter);
    });
    host.extra_edges(&mut counter);

    // Roots: nodes with a reference from outside the heap graph.
    let mut m = Marker::new(host.record_parents());
    heap.for_each_live(|b| {
        // SAFETY: a live box of this heap.
        let b = unsafe { &*b };
        if b.strong() > b.gc_refs() {
            m.mark(b);
        }
    });
    host.extra_roots(&mut m);

    mark_all(host, &mut m);
    host.weak_pass(&m);
    let marked = m.marked;
    let weak_holders = std::mem::take(&mut m.weak_holders);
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
        garbage: 0,
        resurrected: 0,
    };
    if keep_marks {
        for &h in &weak_holders {
            // SAFETY: a weak holder was marked, so it is alive (and held by its holders).
            let holder = unsafe { view(h) };
            holder.borrow_mut().sweep_weak(|target| !target.gc_marked());
        }
        drop(weak_holders);
        if H::FINALIZES && !garbage.is_empty() && host.finalize(&garbage) {
            stats.resurrected = recheck(&mut garbage);
        }
        heap.for_each_live(|b| unsafe { (*b).gc_reset() });
    }
    stats.garbage = garbage.len();

    // Sweep: clear the garbage to break its cycles; once `garbage` drops, refcounts reach zero
    // and the slots are freed.
    host.evict_all(&garbage);
    for node in &garbage {
        host.evict(node);
        node.borrow_mut().clear();
    }
    host.after_clear();
    IN_COLLECTION.store(false, Ordering::Relaxed);
    drop(garbage);
    host.after_drop();
    heap.trim_after_collection();
    host.after_sweep(&stats);
    stats
}

/// After finalizers ran: keep the garbage that is reachable from outside the garbage again.
/// Counts references among the garbage (payload edges only), roots every garbage box whose
/// strong count exceeds them plus the collector's own hold, marks from those roots, and takes
/// the marked boxes out of `garbage`. Returns how many were taken out.
fn recheck<T: GcPayload>(garbage: &mut Vec<Gc<T>>) -> usize {
    for g in garbage.iter() {
        g.gc_reset();
    }
    let mut counter = GarbageCounter(PhantomData);
    for g in garbage.iter() {
        T::trace(&g.borrow(), 0, usize::MAX, &mut counter);
    }
    let mut m = Marker::new(false);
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
            while let Some(next) = T::trace(&node.borrow(), from, MARK_STEP, &mut m) {
                from = next;
            }
            continue;
        }
        if !m.pending.is_empty() && m.resolve_pending() {
            continue;
        }
        break;
    }
    let before = garbage.len();
    garbage.retain(|g| !g.gc_marked());
    before - garbage.len()
}

#[cfg(test)]
mod tests;
