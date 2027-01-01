//! Single-owner managed C ABI. Live native handles are ordinary counted
//! roots in the VM heap. A borrowed raw handle never acquires a hidden count.
//!
//! # Safety
//! The host supplies a live context on its owner thread. A non-null handle
//! must refer to a live VM allocation of this payload. A result slot is
//! writable, empty and distinct from live inputs. Calls never unwind. No
//! observer may reenter the context or retain a borrow. A managed entry
//! may call other managed functions while the caller owns its arguments.
//! No address of a borrowed result or transient frame may escape.
use crate::aot_abi::*;
use crate::collect::compact::{Counted, Workspace, WorkspaceError};
use crate::collect::Stats;
use crate::heap::{inline, Gc, GcBox, GcPayload, GcScratch, Heap, Visitor};
#[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
use crate::heap::CHUNK_BYTES;
use alloc::boxed::Box;
use core::{cell::{Cell, RefCell}, mem::{offset_of, ManuallyDrop}, ptr};

#[cfg(feature = "aot-array")]
mod array;
#[cfg(feature = "aot-array")]
pub use array::*;
#[cfg(feature = "aot-record")]
mod record;
#[cfg(feature = "aot-record")]
pub use record::*;
#[cfg(feature = "aot-string")]
mod text;
#[cfg(feature = "aot-string")]
pub use text::*;
#[cfg(feature = "aot-table")]
mod map;
#[cfg(feature = "aot-table")]
pub use map::*;
#[cfg(feature = "aot-call")]
mod call;
#[cfg(feature = "aot-call")]
pub use call::*;
#[cfg(feature = "aot-exception")]
mod exception;
#[cfg(feature = "aot-exception")]
pub use exception::*;
#[cfg(feature = "aot-dynamic-base")]
pub mod dynamic;
#[cfg(feature = "aot-resume")]
mod resume;
#[cfg(feature = "aot-resume")]
pub use resume::*;

pub type Handle = *const GcBox<Payload>;

// An empty payload is safe to trace during construction and after clearing.
// Disabled services contribute neither a tag arm nor storage or drop code.
enum Kind {
    Empty,
    #[cfg(feature = "aot-array")]
    Vector,
    #[cfg(feature = "aot-record")]
    Record(record::Fields),
    #[cfg(feature = "aot-call")]
    Closure { fields: record::Fields, entry: Entry },
    #[cfg(feature = "aot-string")]
    Text(text::Text),
    #[cfg(feature = "aot-resume")]
    Frame(resume::Saved),
    #[cfg(feature = "aot-table")]
    Map(map::Map<u32>),
    #[cfg(feature = "aot-number-map")]
    NumberMap(map::Map<u64>),
    #[cfg(feature = "aot-dynamic-base")]
    Dynamic(dynamic::Object),
}

/// Each payload belongs to one VM slot. Fixed numeric arrays and record
/// fields share its zeroed inline tail without a second heap allocation.
#[cfg_attr(feature = "aot-dynamic-base", repr(C))]
pub struct Payload {
    /// What compiled code can read directly, see `VIEW_OFFSET`.
    #[cfg(feature = "aot-dynamic-base")]
    view: u64,
    /// The shape of the fields that lie in the slot of this, see `RECORD_SHAPE`.
    #[cfg(feature = "aot-dynamic-base")]
    shape: u64,
    scratch: GcScratch,
    #[cfg(any(feature = "aot-array", feature = "aot-table", feature = "aot-call", feature = "aot-dynamic-base"))]
    length: u32,
    kind: Kind,
}

// The compact collector visits each payload for counting, probing and
// marking. Share the traversal in per-program builds, including all weak
// and guarded edges. Shared archives keep the statically dispatched paths.
#[cfg(all(feature = "aot-specialize", feature = "aot-dynamic-base"))]
impl Visitor<Payload> for &mut dyn Visitor<Payload> {
    fn strong(&mut self, target: &GcBox<Payload>) { (**self).strong(target); }
    fn weak(&mut self, target: &GcBox<Payload>) { (**self).weak(target); }
    fn guarded(&mut self, target: &GcBox<Payload>, guard: &GcBox<Payload>) { (**self).guarded(target, guard); }
    fn reach(&mut self, target: &GcBox<Payload>) { (**self).reach(target); }
}

// SAFETY: the aligned slot holds a complete Payload and its scratch field.
// Each counted field is visited once. Clear drops all outgoing edges.
unsafe impl GcPayload for Payload {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = offset_of!(Self, scratch);
    #[cfg(not(feature = "aot-dynamic-base"))]
    const SLOT_SIZES: &'static [usize] = &inline::slots::<Self>();
    #[cfg(feature = "aot-dynamic-base")]
    const SLOT_SIZES: &'static [usize] = &dynamic::TABLE_SLOTS;

    #[inline(always)]
    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        #[cfg(all(feature = "aot-dynamic-base", not(feature = "aot-specialize")))]
        if let Kind::Dynamic(object) = &self.kind {
            if from == 0 && limit == usize::MAX && object.trace_record(self.shape, visitor) { return None; }
        }
        #[cfg(all(feature = "aot-specialize", feature = "aot-dynamic-base"))]
        let visitor = &mut (visitor as &mut dyn Visitor<Self>);
        self.trace_any(from, limit, visitor)
    }

    fn clear(&mut self) {
        #[cfg(feature = "aot-dynamic-base")]
        { self.shape = 0; }
        self.kind = Kind::Empty;
    }

    #[cfg(feature = "aot-dynamic-base")]
    const DIES_IN_ANY_ORDER: bool = true;

    #[cfg(feature = "aot-dynamic-base")]
    #[inline(always)]
    unsafe fn drop_words(this: *mut Self, later: impl FnMut(Gc<Self>), _shared: impl FnMut(Gc<Self>)) -> bool {
        // SAFETY: as here.
        match &(*this).kind {
            Kind::Dynamic(object) => object.drop_record((*this).shape, later),
            _ => false,
        }
    }

    #[cfg(feature = "aot-lib-objects")]
    #[inline(always)]
    unsafe fn wait(this: *mut Self, later: impl FnMut(Gc<Self>)) -> bool {
        // SAFETY: as here.
        let shape = (*this).shape;
        match &mut (*this).kind {
            Kind::Dynamic(object) => object.wait(GcBox::of_payload(this), shape, later),
            _ => false,
        }
    }

    #[cfg(feature = "aot-lib-objects")]
    #[inline(always)]
    unsafe fn wait_alone(this: *mut Self) -> bool {
        // SAFETY: as here.
        match &(*this).kind {
            Kind::Dynamic(dynamic::Object::Bare(b)) => b.wait_alone((*this).shape),
            _ => false,
        }
    }

    #[cfg(feature = "aot-dynamic-base")]
    #[inline(always)]
    unsafe fn let_go(this: *mut Self, later: impl FnMut(Gc<Self>)) {
        // SAFETY: as here.
        if let Kind::Dynamic(object) = &(*this).kind { object.let_go(later); }
    }

    /// Of an object with a table or a function, only that needs a drop.
    #[cfg(feature = "aot-dynamic-base")]
    #[inline(always)]
    unsafe fn drop_in_box(this: *mut Self, _later: impl FnMut(Gc<Self>)) -> bool {
        // SAFETY: the caller gives a dying payload up, and drops nothing of it after this.
        match &mut (*this).kind {
            Kind::Dynamic(dynamic::Object::Table(table)) => table.finish(),
            Kind::Dynamic(dynamic::Object::Function(function)) => function.finish(),
            _ => return false,
        }
        true
    }

    #[cfg(feature = "aot-dynamic-base")]
    fn sweep_weak(&mut self, is_garbage: impl FnMut(&GcBox<Self>) -> bool) {
        if let Kind::Dynamic(dynamic::Object::Table(table)) = &mut self.kind { table.sweep_weak(is_garbage); }
    }
}

// SAFETY: all roots are external counts and every payload edge is traced.
unsafe impl Counted for Payload {
    const ONE_HEAP: bool = true;
}

#[cfg(feature = "aot-observe")]
pub type Observer = unsafe extern "C" fn(u32, u32) -> u32;

/// Observations contain only C-width numbers. No Rust pointers escape.
#[cfg(feature = "aot-observe")]
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Metrics {
    pub allocations: u32,
    pub reads: u32,
    pub writes: u32,
    pub releases: u32,
    pub polls: u32,
    pub observations: u32,
    pub peak_slab_bytes: u32,
    pub live: u32,
    pub owners: u32,
}

impl Payload {
    /// [`GcPayload::trace`] of any kind, apart from the short way for the most frequent ones.
    #[inline(never)]
    fn trace_any<V: Visitor<Self>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        #[cfg(any(feature = "aot-record", feature = "aot-dynamic-base"))]
        match &self.kind {
            #[cfg(feature = "aot-record")]
            Kind::Record(fields) => return fields.trace(from, limit, visitor),
            #[cfg(feature = "aot-resume")]
            Kind::Frame(saved) => return saved.trace(from, limit, visitor),
            #[cfg(feature = "aot-call")]
            Kind::Closure { fields, .. } => return fields.trace(from, limit, visitor),
            #[cfg(feature = "aot-dynamic-base")]
            Kind::Dynamic(object) => return object.trace(from, limit, visitor),
            _ => {}
        }
        let _ = (from, limit, visitor);
        None
    }
}

/// `repr(C)` keeps [`Context::call_stack`] the first word, where compiled code finds it.
#[repr(C)]
pub struct Context {
    /// The address of the [`CallStack`](crate::aot_abi::dynamic::CallStack) of the open module, or zero. 64 bits on
    /// every target, as compiled code reads it, so that byte order does not matter.
    #[cfg(feature = "aot-dynamic-base")]
    call_stack: Cell<u64>,
    heap: Heap<Payload>,
    // Boxes point back to heap. Never form &mut Context with live boxes.
    workspace: RefCell<Workspace<Payload>>,
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    limits: (u32, usize),
    /// Remaining growth collections that may omit the last full trial's survivors.
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    recent: Cell<u8>,
    /// Only dynamic objects get the allowance for tables and captures stored in the slot.
    #[cfg(feature = "aot-dynamic-base")]
    dynamic_slab: usize,
    pending: Cell<u32>,
    #[cfg(feature = "aot-exception")]
    raised: Cell<Option<exception::Raised>>,
    #[cfg(feature = "aot-resume")]
    frames: resume::Domain,
    #[cfg(any(feature = "aot-call", feature = "aot-dynamic-base", feature = "aot-resume"))]
    depth: Cell<u32>,
    owners: Cell<u32>,
    #[cfg(feature = "aot-dynamic-base")]
    dynamic: core::cell::OnceCell<Box<dynamic::State>>,
    #[cfg(feature = "aot-dynamic-base")]
    pace: Cell<(usize, usize)>,
    /// The host sink. Outlives the open module, which a host may set it before.
    #[cfg(feature = "aot-dynamic-base")]
    output: Cell<Option<dynamic::Output>>,
    #[cfg(feature = "aot-dynamic-base")]
    clock: Cell<Option<dynamic::Clock>>,
    #[cfg(feature = "aot-dynamic-base")]
    native_stack: Cell<dynamic::NativeStack>,
    #[cfg(feature = "aot-observe")]
    metrics: Cell<Metrics>,
    #[cfg(feature = "aot-observe")]
    observer: Cell<Option<Observer>>,
}

#[cfg(feature = "aot-dynamic-base")]
const _: () = assert!(offset_of!(Context, call_stack) == 0);

impl Context {
    /// Collect after another survivor set's worth of growth, with enough room
    /// for a burst of short-lived objects even on an otherwise empty heap.
    const MIN_GROWTH: i64 = 4096;

    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    fn growth(live: i64) -> i64 { live.max(Self::MIN_GROWTH) }

    #[cfg(feature = "aot-observe")]
    fn record(&self, edit: impl FnOnce(&mut Metrics)) {
        let mut counters = self.metrics.get();
        edit(&mut counters);
        self.metrics.set(counters);
    }

    #[cfg(any(feature = "aot-call", feature = "aot-resume"))]
    fn with_depth(&self, run: impl FnOnce() -> u32) -> u32 {
        let depth = self.depth.get();
        if depth >= MAX_CALL_DEPTH { return self.fail(RESOURCE, CALL_DEPTH); }
        self.depth.set(depth + 1);
        let status = run();
        self.depth.set(depth);
        status
    }

    fn fail(&self, status: u32, kind: u32) -> u32 {
        if self.pending.get() == 0 { self.pending.set(kind); }
        status
    }

    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    fn allocate(&self, _length: u32, size: usize, budget: usize) -> Result<Gc<Payload>, u32> {
        if size > inline::MAX_BYTES { return Err(self.fail(RESOURCE, ALLOCATION)); }
        self.reserve_slot(|| self.heap.try_alloc_inline(Payload {
            #[cfg(feature = "aot-dynamic-base")]
            view: dynamic::no_view(),
            #[cfg(feature = "aot-dynamic-base")]
            shape: 0,
            scratch: GcScratch::new(), kind: Kind::Empty,
            #[cfg(any(feature = "aot-array", feature = "aot-table", feature = "aot-call", feature = "aot-dynamic-base"))]
            length: _length,
        }, size, budget))
    }

    /// A slot class can run out of chunks before the live-object ceiling. A failed
    /// reservation owns nothing, so it is safe to retry before publishing an error.
    /// Never collect between claiming a raw slot and initializing its payload.
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    #[inline]
    fn reserve_slot<T>(&self, mut take: impl FnMut() -> Result<T, crate::heap::SlabError>) -> Result<T, u32> {
        if self.owners.get() == u32::MAX { return Err(self.fail(RESOURCE, ALLOCATION)); }
        // Compiled allocations consume the same countdown when taking a free slot directly.
        let slot = if self.heap.counters().left() > 0 {
            match take() {
                Ok(slot) => slot,
                Err(error) => self.retry_slot(Some(error), take)?,
            }
        } else {
            self.retry_slot(None, take)?
        };
        #[cfg(feature = "aot-observe")]
        self.record_allocation();
        Ok(slot)
    }

    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    #[cold]
    #[inline(never)]
    fn retry_slot<T>(&self, mut pressure: Option<crate::heap::SlabError>, mut take: impl FnMut() -> Result<T, crate::heap::SlabError>) -> Result<T, u32> {
        loop {
            let collected = self.collect_for_allocation(pressure.is_none());
            // A due countdown alone can wait for an edit to finish. A failed slot needs a collection.
            if (!collected && pressure.is_some()) || self.heap.live_objects() >= i64::from(self.limits.0) {
                return Err(self.fail(RESOURCE, ALLOCATION));
            }
            if matches!(pressure, Some(crate::heap::SlabError::OutOfMemory)) {
                // The allocator itself is short of memory. Return even warm spares before retrying.
                self.heap.trim_spares(0);
            }
            match take() {
                // A scheduled trial may have freed only slots of another class. A real failure
                // still gets one full collection before we refuse it.
                Err(error) if collected && pressure.is_none() => pressure = Some(error),
                result => return result.map_err(|_| self.fail(RESOURCE, ALLOCATION)),
            }
        }
    }

    /// Retry an independent backing allocation only if failure left its input intact.
    /// Drop all payload borrows before the retry. A caller in the middle of an edit
    /// leaves collection due instead, just like a slab allocation under a borrow.
    #[cfg(any(feature = "aot-string", feature = "aot-table"))]
    #[inline(always)]
    fn try_storage<T>(&self, mut take: impl FnMut() -> Option<T>) -> Result<T, u32> {
        if let Some(value) = take() { return Ok(value); }
        self.retry_storage(take)
    }

    #[cfg(any(feature = "aot-string", feature = "aot-table"))]
    #[cold]
    #[inline(never)]
    fn retry_storage<T>(&self, take: impl FnOnce() -> Option<T>) -> Result<T, u32> {
        if self.collect_for_allocation(false) {
            self.heap.trim_spares(0);
            if let Some(value) = take() { return Ok(value); }
        }
        Err(self.fail(RESOURCE, ALLOCATION))
    }

    fn collection_waits(&self, _growth: bool) -> impl FnMut(&Stats, &GcBox<Payload>) -> bool + '_ {
        #[cfg(feature = "aot-lib-objects")]
        return self.waits(_growth);
        #[cfg(not(feature = "aot-lib-objects"))]
        |_: &Stats, _: &GcBox<Payload>| false
    }

    /// Keep a single collector instantiation for growth, allocation failure,
    /// explicit polls and shutdown. A host poll has no active payload edits.
    fn trial(
        &self, workspace: &mut Workspace<Payload>, recent: bool, defer_edits: bool,
        waits: &mut impl FnMut(&Stats, &GcBox<Payload>) -> bool,
    ) -> Option<Result<Stats, WorkspaceError>> {
        let busy = |node: &Gc<Payload>| defer_edits && node.is_borrowed();
        workspace.collect_reserved(&self.heap, recent, busy, waits)
    }

    /// A service may still be editing a payload when its backing storage
    /// needs to grow. Even reading collector scratch would alias that borrow.
    /// Defer to the next safe reservation instead of tracing a partial graph.
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    #[cold]
    #[inline(never)]
    pub(super) fn collect_for_allocation(&self, growth: bool) -> bool {
        #[cfg(feature = "aot-lib-objects")]
        self.drop_spares();
        let live = self.heap.live_objects();
        let rounds = self.recent.replace(0);
        // Only a regular countdown, never a failed allocation, deferred edit or hard ceiling.
        // Keep the *same* live ceiling after a recent pass. Garbage cannot buy a larger interval.
        let mut recent = growth && rounds != 0 && self.heap.counters().left() == 0
            && live >= Self::MIN_GROWTH && live < i64::from(self.limits.0);
        let worthwhile = |stats: &Stats| stats.garbage as i64 >= live / 8;
        // Memory is short unless this is about growth.
        let mut waits = self.collection_waits(growth);
        let result = self.workspace.try_borrow_mut().ok().and_then(|mut workspace| {
            let result = self.trial(&mut workspace, recent, true, &mut waits)?;
            if recent && !result.as_ref().is_ok_and(worthwhile) {
                recent = false;
                return self.trial(&mut workspace, false, true, &mut waits);
            }
            Some(result)
        });
        if let Some(result) = result {
            #[cfg(feature = "aot-observe")]
            self.record(|m| m.polls = m.polls.saturating_add(1));
            // Refill warm slots between automatic collections. Keep at most
            // one minimum interval of empty chunks across all classes. A
            // different class at its budget can still reclaim every spare.
            let largest = Payload::SLOT_SIZES.iter().copied().max().unwrap_or(0);
            self.heap.trim_spares((Self::MIN_GROWTH as usize * largest).div_ceil(CHUNK_BYTES));
            if recent {
                self.recent.set(rounds - 1);
                return true;
            }
            // A stable population alongside substantial churn pays for skipping it.
            if growth && live >= Self::MIN_GROWTH && result.as_ref().is_ok_and(|s| worthwhile(s) && s.marked as i64 >= live / 8) {
                self.recent.set(3);
            }
            if self.collection_status(result) == OK { return true; }
        }
        self.heap.set_due(0);
        false
    }

    #[cfg(feature = "aot-observe")]
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    fn record_allocation(&self) {
        self.record(|m| {
            m.allocations = m.allocations.saturating_add(1);
            let used = self.heap.chunk_count().saturating_mul(CHUNK_BYTES);
            m.peak_slab_bytes = m.peak_slab_bytes.max(used.min(u32::MAX as usize) as u32);
        });
    }

    /// A slot of `class` for a new object, which the caller writes before anything else happens.
    #[cfg(feature = "aot-dynamic-base")]
    #[inline]
    fn claim(&self, class: usize) -> Result<*mut GcBox<Payload>, u32> {
        self.reserve_slot(|| self.heap.try_alloc(class, self.dynamic_slab))
    }

    unsafe fn owns(&self, handle: Handle) -> bool {
        if handle.is_null() { return false; }
        let root = ManuallyDrop::new(Gc::from_raw(handle));
        self.heap.owns(&root)
    }

    /// Reserve a slot and prepare the entire value under its initial root.
    /// On any failure that root drops locally and the output stays untouched.
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    unsafe fn construct(
        &self, length: u32, bytes: usize, out: *mut Handle,
        init: impl FnOnce(Handle) -> Result<Kind, u32>,
    ) -> u32 {
        if out.is_null() { return INVALID; }
        let object = match self.allocate(length, bytes, self.limits.1) {
            Ok(root) => root,
            Err(status) => return status,
        };
        let kind = match init(Gc::as_ptr(&object)) {
            Ok(kind) => kind,
            Err(status) => return status,
        };
        object.borrow_mut().kind = kind;
        self.publish(object, out);
        OK
    }

    unsafe fn publish(&self, object: Gc<Payload>, out: *mut Handle) {
        self.owners.set(self.owners.get() + 1);
        out.write_unaligned(Gc::into_raw(object));
    }

    fn poll(&self) -> u32 {
        #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
        self.recent.set(0);
        #[cfg(feature = "aot-observe")]
        self.record(|m| m.polls = m.polls.saturating_add(1));
        #[cfg(feature = "aot-lib-objects")]
        self.drop_spares();
        let Ok(mut workspace) = self.workspace.try_borrow_mut() else { return INVALID };
        let Some(result) = self.trial(&mut workspace, false, false, &mut self.collection_waits(false)) else { return INVALID };
        self.heap.trim_after_collection();
        self.collection_status(result)
    }

    fn collection_status(&self, result: Result<Stats, WorkspaceError>) -> u32 {
        match result {
            Ok(_) => {
                #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
                {
                    let live = self.heap.live_objects();
                    // Objects that wait are not made anew, so the next collection comes that much earlier.
                    #[cfg(feature = "aot-lib-objects")]
                    let live = live - self.spares();
                    self.heap.set_due((live + Self::growth(live)).min(i64::from(self.limits.0)));
                }
                OK
            }
            Err(_) => self.fail(RESOURCE, ALLOCATION),
        }
    }
}

/// Create a context with a fixed collection workspace. Use the existing
/// `gc-fallible-init` preset on freestanding nightly to report refusal of
/// startup control allocations too. A null result owns nothing.
#[no_mangle]
pub extern "C" fn lumen_v1_context_new(max_live: u32, max_chunks: u32) -> *mut Context {
    let Some((workspace, _slab_budget)) = inline::fixed_limits::<Payload>(max_live as usize, max_chunks as usize)
        else { return ptr::null_mut() };
    // SAFETY: no allocations occur in this heap until its context is boxed.
    let Ok(heap) = (unsafe { Heap::for_embedding() }) else { return ptr::null_mut() };
    heap.set_due(Context::MIN_GROWTH.min(i64::from(max_live)));
    inline::try_box(Context {
        heap, workspace: RefCell::new(workspace),
        #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
        limits: (max_live, _slab_budget),
        #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
        recent: Cell::new(0),
        #[cfg(feature = "aot-dynamic-base")]
        dynamic_slab: dynamic::slab_budget(_slab_budget),
        pending: Cell::new(0), owners: Cell::new(0),
        #[cfg(feature = "aot-exception")]
        raised: Cell::new(None),
        #[cfg(feature = "aot-resume")]
        frames: resume::Domain::new(max_live),
        #[cfg(any(feature = "aot-call", feature = "aot-dynamic-base", feature = "aot-resume"))]
        depth: Cell::new(0),
        #[cfg(feature = "aot-dynamic-base")]
        call_stack: Cell::new(0),
        #[cfg(feature = "aot-dynamic-base")]
        dynamic: core::cell::OnceCell::new(),
        #[cfg(feature = "aot-dynamic-base")]
        pace: Cell::new((0, 0)),
        #[cfg(feature = "aot-dynamic-base")]
        output: Cell::new(None),
        #[cfg(feature = "aot-dynamic-base")]
        clock: Cell::new(None),
        #[cfg(feature = "aot-dynamic-base")]
        native_stack: Cell::default(),
        #[cfg(feature = "aot-observe")]
        metrics: Cell::default(),
        #[cfg(feature = "aot-observe")]
        observer: Cell::new(None),
    }).map_or(ptr::null_mut(), Box::into_raw)
}

/// # Safety
/// Follows the module contract. A failed close leaves the context usable.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_context_close(raw: *mut Context) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.owners.get() != 0 { return LIVE; }
    #[cfg(any(feature = "aot-call", feature = "aot-dynamic-base", feature = "aot-resume"))]
    if ctx.depth.get() != 0 { return LIVE; }
    #[cfg(feature = "aot-jobs")]
    if !ctx.frames.idle() { return LIVE; }
    // A discarded exception must stop rooting the graph before the last poll.
    #[cfg(feature = "aot-exception")]
    ctx.raised.set(None);
    // The module state roots registers, constants and globals, so it must go
    // before the last poll collects what only cycles keep alive.
    #[cfg(feature = "aot-dynamic-base")]
    {
        if ctx.dynamic.get().is_some_and(|s| !s.activations.borrow().is_empty()) { return LIVE; }
        // SAFETY: the checks above leave no running call, and the owner thread
        // holds no reference into the state while it is taken.
        #[cfg(feature = "aot-lib-objects")]
        ctx.drop_spares();
        #[cfg(all(feature = "aot-lib-objects", not(feature = "hosted")))]
        ctx.heap.have_wait(false);
        (*raw).call_stack.set(0);
        drop((*raw).dynamic.take());
    }
    let ctx = &*raw;
    let status = ctx.poll();
    if status != OK { return status; }
    if ctx.heap.live_objects() != 0 { return LIVE; }
    drop(Box::from_raw(raw));
    OK
}

/// # Safety
/// The caller owns the context and consumes any pending failure.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_take_error(raw: *mut Context) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    #[cfg(feature = "aot-exception")]
    ctx.raised.set(None);
    ctx.pending.take()
}

/// # Safety
/// The slot contains a live owner. Read exactly one native pointer, even
/// on a big-endian target with 32-bit addresses and 64-bit SSA addresses.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_borrow_slot(slot: *const Handle) -> Handle {
    slot.read_unaligned()
}

/// # Safety
/// See the module contract. The output receives a separate strong count.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_retain(raw: *mut Context, handle: Handle, out: *mut Handle) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || !ctx.owns(handle) || ctx.owners.get() == u32::MAX { return INVALID; }
    Gc::increment_strong_count(handle);
    ctx.publish(Gc::from_raw(handle), out);
    OK
}

/// # Safety
/// Consume exactly one owner from this context. Never clear a pending
/// exception during cleanup.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_release(raw: *mut Context, handle: Handle) {
    let Some(ctx) = raw.as_ref() else { return };
    if !ctx.owns(handle) || ctx.owners.get() == 0 { return; }
    #[cfg(feature = "aot-resume")]
    ctx.frames.release(raw, handle);
    ctx.owners.set(ctx.owners.get() - 1);
    #[cfg(feature = "aot-observe")]
    ctx.record(|m| m.releases = m.releases.saturating_add(1));
    Gc::decrement_strong_count(handle);
}

/// # Safety
/// Only the owner may poll, outside observer hooks, interrupts or live
/// borrows. A resume entry runs outside all payload borrows and may poll.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_poll(raw: *mut Context) -> u32 {
    raw.as_ref().map_or(INVALID, Context::poll)
}

/// # Safety
/// The optional callback may not reenter, poll, suspend or unwind.
#[cfg(feature = "aot-observe")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_set_observer(raw: *mut Context, observer: Option<Observer>) {
    if let Some(ctx) = raw.as_ref() { ctx.observer.set(observer); }
}

/// # Safety
/// The handle has an explicit owner across collection. Only counters,
/// never a borrowed reference, are exposed to the host.
#[cfg(feature = "aot-observe")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_observe(raw: *mut Context, handle: Handle) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !ctx.owns(handle) { return INVALID; }
    let status = ctx.poll();
    if status != OK { return status; }
    ctx.record(|m| m.observations = m.observations.saturating_add(1));
    ctx.observer.get().map_or(OK, |f| f(ctx.heap.live_objects() as u32, ctx.owners.get()))
}

/// # Safety
/// The host supplies writable space for one Metrics record.
#[cfg(feature = "aot-observe")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_metrics(raw: *const Context, out: *mut Metrics) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    out.write_unaligned(Metrics { live: ctx.heap.live_objects() as u32, owners: ctx.owners.get(), ..ctx.metrics.get() });
    OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_and_teardown_are_fallible() {
        assert!(lumen_v1_context_new(0, 1).is_null());
        assert!(lumen_v1_context_new(1, 0).is_null());
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            assert!(!ctx.is_null());
            assert_eq!(lumen_v1_take_error(ctx), OK);
            assert_eq!(lumen_v1_poll(ctx), OK);
            assert_eq!(lumen_v1_context_close(ctx), OK);
            assert_eq!(lumen_v1_context_close(ptr::null_mut()), INVALID);
            assert_eq!(lumen_v1_poll(ptr::null_mut()), INVALID);
        }
    }

    #[cfg(feature = "aot-array")]
    #[test]
    fn reuse_does_not_expose_a_previous_tail_or_extend_the_lease() {
        unsafe {
            let ctx = lumen_v1_context_new(2, 1);
            for _ in 0..64 {
                let mut h = ptr::null();
                assert_eq!(lumen_v1_array_new_f64(ctx, 64, &mut h), OK);
                assert_eq!(lumen_v1_borrow_slot(&h), h);
                let mut out = -1.;
                assert_eq!(lumen_v1_array_get_f64(ctx, h, 63, &mut out), OK);
                assert_eq!(out.to_bits(), 0);
                assert_eq!(lumen_v1_array_set_f64(ctx, h, 63, 23.), OK);
                assert_eq!(lumen_v1_array_set_f64(ctx, h, 64, 77.), EXCEPTION);
                assert_eq!(lumen_v1_take_error(ctx), BOUNDS);
                assert_eq!(lumen_v1_array_get_f64(ctx, h, 63, &mut out), OK);
                assert_eq!(out, 23.);
                lumen_v1_release(ctx, h);
                assert_eq!(lumen_v1_poll(ctx), OK);
                assert_eq!((*ctx).owners.get(), 0);
                assert_eq!((*ctx).heap.live_objects(), 0);
            }
            let mut out = ptr::null();
            assert_eq!(lumen_v1_array_new_f64(ctx, 65, &mut out), RESOURCE);
            assert!(out.is_null());
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[cfg(all(feature = "aot-array", feature = "aot-observe"))]
    #[test]
    fn observer_sees_one_live_root_across_collection() {
        unsafe extern "C" fn observer(live: u32, owners: u32) -> u32 {
            if live == 1 && owners == 1 { 71 } else { 72 }
        }
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            let mut h = ptr::null();
            assert_eq!(lumen_v1_array_new_f64(ctx, 1, &mut h), OK);
            lumen_v1_set_observer(ctx, Some(observer));
            assert_eq!(lumen_v1_observe(ctx, h), 71);
            lumen_v1_release(ctx, h);
            let mut m = Metrics::default();
            assert_eq!(lumen_v1_metrics(ctx, &mut m), OK);
            assert_eq!((m.allocations, m.releases, m.owners, m.live), (1, 1, 0, 0));
            assert_eq!((m.polls, m.observations), (1, 1));
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }
}
