//! Cycle collection for hosts with counted strong, weak and guarded edges.
//!
//! A full collection needs one handle per candidate and no separate mark stack.
//! A stepped collection first estimates the reachable subgraph across safe
//! points. Only indices survive a yield. Neither pointers nor handles to dead
//! objects are kept, and a reused slot is always looked up again.
//!
//! The estimate can be stale. It is used *only to exclude* likely survivors
//! from the final trial deletion. At one safe point we recount the candidates'
//! current edges. Every edge from outside the set (including a native handle
//! or a new store by compiled code) then counts as an external root. A stale
//! estimate can postpone reclamation, never justify clearing a live object.
//! Weak holders stay in the set so their entries can be swept. A new weak
//! edge in an excluded holder conservatively roots its target for this cycle.
//!
//! The final pass is atomic. Its work is one slab walk plus tracing, clearing
//! and releasing the candidates. A budget limits speculative work, not time.

use super::{reset_boxes, view, Counter, Scratch, Stats};
use crate::heap::{settle, Cursor, Gc, GcBox, GcPayload, Heap, Scope, Visitor, MAX_GC_INDEX};
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

/// Opt-in for simple hosts. Hosts with finalizers, shared uncounted
/// edges or side tables use [`super::collect`] instead.
///
/// # Safety
/// All edges keeping an object alive must own a strong count. Trace each
/// internal count exactly once as strong, weak or guarded. Other
/// counted handles are external roots. A partial trace must tolerate a stale
/// starting position after mutation. No host hooks may be required to keep
/// objects alive, clear cycles or evict their addresses. Callbacks must not
/// reenter the collector or change the graph while it is being traced.
pub unsafe trait Counted: GcPayload {
    /// No box refers to one of another heap, so that a collection may count references before it knows all of
    /// its boxes. In a box of another heap, such a count would still be there when that heap is collected.
    const ONE_HEAP: bool = false;

    /// Refresh derived metadata such as weak-table modes before tracing.
    fn prepare(_node: &Gc<Self>) {}

    /// End position of a resumable trace. Growable payloads should return
    /// their current length so appending between polls can't stall a pass.
    fn trace_bound(&self) -> usize {
        usize::MAX
    }
}

/// A hosted language with a counted heap bound to the calling thread.
/// The workspace lives with the caller. It can be fixed in size and reused
/// across frames without changing the heap's owner or the language runtime.
pub trait ThreadHeap: Counted {
    fn with_heap<R>(f: impl FnOnce(&Heap<Self>) -> R) -> R;
}

impl<T: ThreadHeap> Workspace<T> {
    /// Advance the current thread's heap at a safe point between script calls.
    pub fn step_current(&mut self, work: usize) -> Result<Option<Stats>, WorkspaceError> {
        T::with_heap(|heap| self.step(heap, work))
    }

    /// Discard any partial estimate and check the whole current heap.
    pub fn collect_current(&mut self) -> Result<Stats, WorkspaceError> {
        T::with_heap(|heap| self.collect(heap))
    }
}

/// Failure happens before weak sweeping or clearing. The graph remains intact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceError {
    /// The fixed workspace or the scratch word's index range was exhausted.
    Full,
    /// Reserving the candidate vector failed.
    OutOfMemory,
}

/// Reusable candidate storage. No handles are retained between calls. A fixed
/// workspace makes the collector's own storage independent of allocation
/// success during a collection (payload destructors have their own costs).
pub struct Workspace<T: Counted> {
    nodes: Vec<Gc<T>>,
    fixed_limit: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trial {
    Full,
    Probed,
    Recent,
}

/// Keep the reserved buffer even if a payload panics and the embedder
/// catches the unwind. A fixed workspace must never have to allocate again.
struct Holds<'a, T: Counted>(&'a mut Vec<Gc<T>>);

impl<T: Counted> Drop for Holds<'_, T> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

impl<T: Counted> Default for Workspace<T> {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            fixed_limit: None,
        }
    }
}

impl<T: Counted> Workspace<T> {
    /// Reserve up front. Any remainder smaller than a handle is unused.
    pub fn fixed(bytes: usize) -> Result<Self, WorkspaceError> {
        let limit = (bytes / core::mem::size_of::<Gc<T>>()).min(MAX_GC_INDEX);
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(limit)
            .map_err(|_| WorkspaceError::OutOfMemory)?;
        Ok(Self {
            nodes,
            fixed_limit: Some(limit),
        })
    }

    pub fn capacity_bytes(&self) -> usize {
        self.nodes.capacity() * core::mem::size_of::<Gc<T>>()
    }

    /// Return a growable workspace's cached storage after a burst. Preserve
    /// fixed reservations so a host can still collect under memory pressure.
    pub fn release_unused(&mut self) -> usize {
        if self.fixed_limit.is_some() {
            return 0;
        }
        let bytes = self.capacity_bytes();
        self.nodes = Vec::new();
        bytes
    }

    /// Discard any partial estimate and examine the entire current graph.
    pub fn collect(&mut self, heap: &Heap<T>) -> Result<Stats, WorkspaceError> {
        let result = self.collect_untrimmed(heap, |_| false, |_, _| false).expect("unconditional collection");
        heap.trim_after_collection();
        result
    }

    /// Full collection for a caller that chooses how many empty chunks to keep.
    /// Return None before tracing if any box is busy. The check must only read
    /// the box header, since even collector scratch lives inside the payload.
    /// `waits` tells which garbage may [wait](GcPayload::wait) for others like it.
    pub(crate) fn collect_untrimmed(
        &mut self,
        heap: &Heap<T>,
        busy: impl Fn(&Gc<T>) -> bool,
        waits: impl FnMut(&Stats, &GcBox<T>) -> bool,
    ) -> Option<Result<Stats, WorkspaceError>> {
        self.collect_since(heap, false, busy, waits)
    }

    /// A recent trial can leave prior survivors out. Their counts into the set
    /// are external roots, even for stores made without a write barrier. Use
    /// only between full trials and never to decide that an allocation must fail.
    pub(crate) fn collect_since(
        &mut self,
        heap: &Heap<T>,
        recent: bool,
        busy: impl Fn(&Gc<T>) -> bool,
        waits: impl FnMut(&Stats, &GcBox<T>) -> bool,
    ) -> Option<Result<Stats, WorkspaceError>> {
        self.finish::<false>(heap, Self::begin(heap, recent, &busy)?, busy, waits)
    }

    fn begin(heap: &Heap<T>, recent: bool, busy: &impl Fn(&Gc<T>) -> bool) -> Option<Trial> {
        let clean = matches!(heap.scratch.replace(Scratch::Dirty), Scratch::Clean);
        if !clean {
            // A previous deferral may still have the same box borrowed.
            // Its scratch belongs to the payload, so even resetting must wait.
            let mut deferred = false;
            heap.for_each_live_gc(|node| {
                if busy(node) { deferred = true; } else { node.gc_reset(); }
            });
            if deferred { return None; }
        }
        Some(if recent && clean { Trial::Recent } else { Trial::Full })
    }

    /// The managed ABI reserves all handles before publishing its context.
    /// Full and recent trials count on the first walk, without a speculative
    /// probe or any growth of the candidate vector.
    #[cfg(any(test, feature = "aot-managed"))]
    #[inline(never)]
    pub(crate) fn collect_reserved(
        &mut self,
        heap: &Heap<T>,
        recent: bool,
        busy: impl Fn(&Gc<T>) -> bool,
        waits: impl FnMut(&Stats, &GcBox<T>) -> bool,
    ) -> Option<Result<Stats, WorkspaceError>> {
        const { assert!(T::ONE_HEAP); }
        debug_assert!(self.fixed_limit.is_some());
        self.finish::<true>(heap, Self::begin(heap, recent, &busy)?, busy, waits)
    }

    /// Advance the heap's single probe. Each unit visits a slab position or
    /// resumes a payload for up to [`TRACE_BATCH`] positions. `Ok(None)` means
    /// more work remains. A zero budget is a no-op.
    pub fn step(&mut self, heap: &Heap<T>, work: usize) -> Result<Option<Stats>, WorkspaceError> {
        if work == 0 {
            return Ok(None);
        }
        let mut probe = match heap.scratch.replace(Scratch::Dirty) {
            Scratch::Probing(p) => p,
            state => {
                if matches!(state, Scratch::Dirty) {
                    reset_boxes(heap);
                }
                Probe::new(heap)
            }
        };
        if !probe.advance(heap, work) {
            heap.scratch.set(Scratch::Probing(probe));
            return Ok(None);
        }
        let result = self.finish::<false>(heap, Trial::Probed, |_| false, |_, _| false);
        heap.trim_after_collection();
        result.transpose()
    }

    fn finish<const RESERVED: bool>(
        &mut self,
        heap: &Heap<T>,
        trial: Trial,
        busy: impl Fn(&Gc<T>) -> bool,
        mut waits: impl FnMut(&Stats, &GcBox<T>) -> bool,
    ) -> Option<Result<Stats, WorkspaceError>> {
        let limit = self.fixed_limit.unwrap_or(MAX_GC_INDEX);
        let holds = Holds(&mut self.nodes);
        let nodes = &mut *holds.0;
        let mut skipped = 0;
        // Avoid repeated growth and transient old + new buffers during a
        // full collection. A probe often needs space for far fewer nodes.
        let mut result = if trial != Trial::Full {
            Ok(())
        } else {
            let count = heap.live_objects().max(0) as usize;
            if count > limit {
                Err(WorkspaceError::Full)
            } else if RESERVED {
                Ok(())
            } else {
                nodes
                    .try_reserve_exact(count)
                    .map_err(|_| WorkspaceError::OutOfMemory)
            }
        };
        let mut deferred = false;
        // Where all the scratch is reset, the counts begin with the walk.
        let ahead = T::ONE_HEAP && (RESERVED || trial != Trial::Probed);
        let mut counter = Among { recent: trial == Trial::Recent };
        // How many boxes there is room for now, where the counts begin with the walk.
        let mut room = if ahead && result.is_ok() { nodes.capacity().min(limit) } else { 0 };
        heap.for_each_live_gc(|node| {
            if deferred || busy(node) {
                deferred = true;
                return;
            }
            if trial == Trial::Recent && node.gc_survived() {
                skipped += 1;
                return;
            }
            let count = nodes.len();
            if count < room {
                // While the slab walk already has the header in hand.
                T::prepare(node);
                node.trace(0, usize::MAX, &mut counter);
                // SAFETY: the capacity is `room` or more.
                unsafe {
                    nodes.as_mut_ptr().add(count).write(node.clone());
                    nodes.set_len(count + 1);
                }
                return;
            }
            // For a reserved trial the fast path above covers every
            // candidate that fits. The checked bound is never bypassed.
            if RESERVED {
                result = Err(WorkspaceError::Full);
                return;
            }
            if trial == Trial::Probed && node.gc_marked() && node.gc_in_set() && node.gc_refs() == 0 {
                skipped += 1;
            } else if result.is_ok() {
                if nodes.len() == limit { result = Err(WorkspaceError::Full); }
                else if nodes.try_reserve(1).is_err() { result = Err(WorkspaceError::OutOfMemory); }
                else {
                    if ahead {
                        T::prepare(node);
                        node.trace(0, usize::MAX, &mut counter);
                        room = nodes.capacity().min(limit);
                    } else {
                        node.gc_enter_set();
                    }
                    nodes.push(node.clone());
                    return;
                }
            }
            if trial == Trial::Probed { node.gc_reset(); }
        });
        if deferred {
            // Holds releases the prefix. The scratch stays dirty: some of it has counts.
            return None;
        }
        if result.is_err() {
            heap.for_each_live_gc(|node| if trial != Trial::Recent || !node.gc_survived() { node.gc_reset(); });
        }
        let full = trial == Trial::Full;
        let result = result.map(|()| {
            if !ahead {
                let mut counter = Counter::new(Scope::Set);
                for node in nodes.iter() {
                    T::prepare(node);
                    node.trace(0, usize::MAX, &mut counter);
                }
            }
            verify(nodes, skipped)
        });
        heap.slab.release_batch(result.as_ref().map_or(0, |s| s.garbage), || {
            if let Ok(stats) = &result { settle(nodes, full, |node| waits(stats, node)); }
            nodes.clear();
        });
        heap.scratch.set(Scratch::Clean);
        Some(result)
    }
}

/// Number of positions passed to a resumable trace in one probe unit.
pub const TRACE_BATCH: usize = 64;

/// Alternate directions to cover both forward and reverse chains. Bound
/// the number of scans even when edges zigzag or the graph keeps changing.
/// Unfinished paths simply stay in the verification set.
const MARK_PASSES: u8 = 3;

#[derive(Clone, Copy)]
enum Phase {
    Count,
    Roots,
    Trace(u8),
}

#[derive(Clone, Copy)]
pub(crate) struct Probe {
    pos: Cursor,
    phase: Phase,
    from: usize,
    bound: usize,
    weak: bool,
    // Marked boxes still awaiting a complete trace. A box can disappear
    // between polls, so a nonzero estimate is only a reason to try another
    // bounded scan. Zero lets a forward chain finish without an empty scan.
    pending: usize,
}

impl Probe {
    fn new<T: Counted>(heap: &Heap<T>) -> Self {
        Self {
            pos: heap.slab.cursor(),
            phase: Phase::Count,
            from: 0,
            bound: 0,
            weak: false,
            pending: 0,
        }
    }

    fn advance<T: Counted>(&mut self, heap: &Heap<T>, mut work: usize) -> bool {
        while work > 0 {
            let reverse = matches!(self.phase, Phase::Trace(2));
            let visited = heap.slab.visit_slice(&mut self.pos, reverse, work, |p| {
                let from = core::mem::take(&mut self.from);
                let weak = core::mem::take(&mut self.weak);
                let Some(p) = p else { return false };
                // SAFETY: this live slot was just looked up in the owning heap.
                // Neither the borrow nor the pointer survives this callback.
                let node = unsafe { view(p) };
                let next = match self.phase {
                    Phase::Count => {
                        if from == 0 {
                            T::prepare(&node);
                        }
                        let obj = node.borrow();
                        if from == 0 {
                            self.bound = obj.trace_bound();
                        }
                        T::trace(&obj, from, TRACE_BATCH, &mut Counter::new(Scope::All))
                    }
                    Phase::Roots => {
                        if node.strong() > node.gc_refs() && !node.gc_marked() {
                            node.gc_set_mark();
                            self.pending = self.pending.saturating_add(1);
                        }
                        None
                    }
                    Phase::Trace(_) if node.gc_marked() && !node.gc_in_set() => {
                        let mut edges = Edges {
                            weak,
                            ..Edges::default()
                        };
                        let obj = node.borrow();
                        if from == 0 {
                            self.bound = obj.trace_bound();
                        }
                        let next = T::trace(&obj, from, TRACE_BATCH, &mut edges);
                        self.pending = self.pending.saturating_add(edges.discovered);
                        if next.is_some_and(|n| n < self.bound) {
                            self.weak = edges.weak;
                        } else {
                            // A growing holder may now have weak edges. Keep
                            // it in the final, current-graph verification.
                            node.gc_set_index((edges.weak || next.is_some()) as usize, true);
                            self.pending = self.pending.saturating_sub(1);
                        }
                        next
                    }
                    Phase::Trace(_) => None,
                };
                let resume = next.filter(|&n| n < self.bound);
                self.from = resume.unwrap_or(0);
                resume.is_some()
            });
            if visited != 0 {
                work -= visited;
                continue;
            }
            self.phase = match self.phase {
                Phase::Count => Phase::Roots,
                Phase::Roots if self.pending != 0 => Phase::Trace(1),
                Phase::Trace(n) if self.pending != 0 && n < MARK_PASSES => Phase::Trace(n + 1),
                _ => return true,
            };
            self.pos = heap.slab.cursor();
            self.from = 0;
            self.weak = false;
        }
        false
    }
}

/// Counts the edges to the boxes of a trial before all of these are known: to all, or if `recent` to those that no
/// trial left before.
struct Among { recent: bool }

impl<T: Counted> Visitor<T> for Among {
    #[inline(always)]
    fn strong(&mut self, target: &GcBox<T>) { target.gc_add_ref_of(self.recent); }
    #[inline(always)]
    fn weak(&mut self, target: &GcBox<T>) { target.gc_add_ref_of(self.recent); }
    #[inline(always)]
    fn guarded(&mut self, target: &GcBox<T>, _: &GcBox<T>) { target.gc_add_ref_of(self.recent); }
    fn reach(&mut self, _: &GcBox<T>) {
        unreachable!("uncounted edges require the general collector")
    }
}

/// During probing we simply set marks. During verification each white box's
/// scratch holds its own one-based index. Marking it replaces that index with
/// the previous head, threading the work list through the boxes themselves.
#[derive(Default)]
struct Edges {
    head: usize,
    verifying: bool,
    weak: bool,
    pending: bool,
    discovered: usize,
}

impl<T: Counted> Visitor<T> for Edges {
    fn strong(&mut self, target: &GcBox<T>) {
        if target.gc_marked() {
            return;
        }
        if self.verifying {
            if target.gc_in_set() {
                let index = target.gc_refs() as usize;
                target.gc_set_index(self.head, true);
                self.head = index;
            }
        } else {
            target.gc_set_mark();
            self.discovered += 1;
        }
    }

    fn weak(&mut self, _: &GcBox<T>) {
        self.weak = true;
    }

    fn guarded(&mut self, target: &GcBox<T>, guard: &GcBox<T>) {
        self.weak = true;
        let scope = if self.verifying { Scope::Set } else { Scope::All };
        if super::live_in_trial(guard, scope) {
            self.strong(target);
        } else if self.verifying && !super::live_in_trial(target, scope) {
            self.pending = true;
        }
    }

    fn reach(&mut self, _: &GcBox<T>) {
        unreachable!("uncounted edges require the general collector")
    }
}

/// Mark the candidates that live. All references within the set have been counted.
fn verify<T: Counted>(nodes: &[Gc<T>], skipped: usize) -> Stats {
    let mut edges = Edges {
        verifying: true,
        ..Edges::default()
    };
    for (i, node) in nodes.iter().enumerate() {
        // The workspace owns exactly one strong reference to each candidate.
        if node.strong() - 1 > node.gc_refs() {
            node.gc_set_index(edges.head, true);
            edges.head = i + 1;
        } else {
            node.gc_set_index(i + 1, false);
        }
    }
    let mut marked = 0;
    let mut pending = 0;
    // Reuse a marked holder's link after tracing. Only weak holders need a
    // second visit. Ordinary objects keep their old link until settlement.
    let mut weak = 0;
    loop {
        while edges.head != 0 {
            let index = edges.head;
            let node = &nodes[index - 1];
            edges.head = node.gc_refs() as usize;
            edges.weak = false;
            edges.pending = false;
            node.trace(0, usize::MAX, &mut edges);
            if edges.pending {
                node.gc_set_index(pending, true);
                pending = index;
            } else if edges.weak {
                node.gc_set_index(weak, true);
                weak = index;
            }
            marked += 1;
        }
        // A newly marked key may unlock a value, which can itself reach keys.
        // Only revisit holders, never allocate a queue of individual entries.
        let mut index = core::mem::take(&mut pending);
        while index != 0 {
            let node = &nodes[index - 1];
            let next = node.gc_refs() as usize;
            edges.pending = false;
            node.trace(0, usize::MAX, &mut edges);
            // Once all guards have a live key or a live value, no future
            // mark can require another visit before sweeping this holder.
            let list = if edges.pending { &mut pending } else { &mut weak };
            node.gc_set_index(*list, true);
            *list = index;
            index = next;
        }
        if edges.head == 0 { break; }
    }
    // Unresolved holders also own weak edges that must be swept.
    for mut index in [weak, pending] {
        while index != 0 {
            let node = &nodes[index - 1];
            index = node.gc_refs() as usize;
            T::sweep_weak_box(node, |t| t.gc_in_set() && !t.gc_marked());
        }
    }
    Stats {
        marked: skipped + marked,
        garbage: nodes.len() - marked,
        ..Stats::default()
    }
}
