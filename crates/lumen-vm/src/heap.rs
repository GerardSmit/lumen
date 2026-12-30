//! The object heap every language allocates its objects in: refcounted boxes ([`GcBox`]) in
//! size-aligned slab chunks ([`Heap`]), counted handles ([`Gc`]), weak handles ([`WeakGc`]),
//! `RefCell`-style borrows whose flag lives in the box header ([`Ref`] / [`RefMut`]), bounded
//! deferred drop, heap counters and the hosted thread binding (`thread_state!`).
//!
//! A language supplies one payload type `T` per heap and implements [`GcPayload`] for it: how
//! the collector traces and clears it, which slot classes (inline tails) its boxes come in,
//! and optional fast-teardown and pair-release hooks.
//!
//! The box header is the JIT contract: `u32` strong count at offset 0, `u16` weak count at 4
//! (its top bit is [`WEAK_FLAG`], free for the payload), `u16` borrow state at 6, the payload at
//! 8 (for any payload aligned to at most 8). Strong and weak counts saturate: a count that
//! reaches its maximum never changes again (the object becomes immortal rather than freed under
//! a live handle).

#[cfg(not(feature = "hosted"))]
use alloc::rc::Rc as Shared;
#[cfg(feature = "hosted")]
use alloc::sync::Arc as Shared;
use alloc::vec::Vec;
#[cfg(feature = "hosted")]
use core::cell::RefCell;
use core::cell::{Cell, UnsafeCell};
use core::ptr::NonNull;
#[cfg(feature = "hosted")]
use core::sync::atomic::Ordering::Relaxed;
#[cfg(feature = "hosted")]
use core::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize};

#[cfg(not(feature = "hosted"))]
mod single;
mod slab;
#[cfg(feature = "jit")]
mod watch;
#[cfg(feature = "jit")]
pub use watch::{changed_at, end_all, end_at, over_at, rely_at, Fact, Flag, Signal};
#[cfg(feature = "heap-inline")]
pub mod inline;
#[cfg(not(feature = "hosted"))]
use single::drop_slow;
pub(crate) use slab::Cursor;

/// Build-time heap policy. A handle finds its slab by masking its address, including
/// during destruction when there need not be a current heap. All heaps in a binary
/// therefore use the same chunk geometry. The object and value ABIs never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Standard,
    Embedded,
    Minimal,
}

pub const PROFILE: Profile = if cfg!(feature = "gc-minimal") {
    Profile::Minimal
} else if cfg!(feature = "gc-embedded") || !cfg!(feature = "hosted") {
    Profile::Embedded
} else {
    Profile::Standard
};

/// Minimum allocation debt before polling for a cycle collection in a simple host.
/// This is a scheduling parameter, not a memory cap.
pub const MIN_GC_DEBT: usize = match PROFILE {
    Profile::Standard => 4 << 20,
    Profile::Embedded => 256 << 10,
    Profile::Minimal => 32 << 10,
};

#[cfg(not(feature = "hosted"))]
pub use slab::SlotReturn;
pub use slab::{granule as release_granule, SlotSource, CHUNK_BYTES, MAX_CLASSES, SLOTS_OFF};

/// A strong count at this value never changes again: an object with 2^32 references is
/// immortal rather than wrapping into a premature free.
pub const STRONG_STICKY: u32 = u32::MAX;
/// Weak count bits of the header's weak word; a count at the mask never changes again (the box
/// is never freed rather than freed under a live weak handle).
pub const WEAK_MASK: u16 = 0x7fff;
/// Top bit of the weak word: a flag owned by the payload (see [`GcPayload::last_but_one`]). A
/// live box's weak word is never zero either way, so the slab's free-slot test is unaffected,
/// and the flag is cleared before the strong owners' implicit weak reference is released.
pub const WEAK_FLAG: u16 = 1 << 15;
/// The borrow state of a mutably borrowed box; shared borrows count up from 1.
pub const BORROW_MUT: u16 = 0x8000;
/// Set in the borrow state of a box with a [`watch`](GcBox::watch), so that whoever tests for a
/// free one takes the way that ends it.
const WATCHED: u16 = 0x4000;
/// Set in the borrow state of a box with facts that are relied on ([`GcBox::rely`]): who writes to it
/// without a borrow leaves those facts alone or takes the way that checks them.
pub const RELIED: u16 = 0x2000;
/// What stays in the borrow state of a box that is not borrowed.
const KEPT: u16 = WATCHED | RELIED;
const BORROW_MAX: u16 = RELIED - 1;

/// Mark bit of a [`GcScratch`]; the low bits count internal references.
const GC_MARK: u32 = 1 << 31;
/// Set on the members of the candidate set of a set collection.
const GC_IN_SET: u32 = 1 << 30;
/// In small heaps a marked box can wait in its slot when the mark stack fills.
const GC_DEFERRED: u32 = match PROFILE {
    Profile::Standard => 0,
    Profile::Embedded | Profile::Minimal => 1 << 29,
};
/// Survived a full counted trial. A new box starts without this hint, including on
/// standalone heaps where there is no young bitmap. Any other scratch reset forgets it.
const GC_SURVIVED: u32 = 1 << 28;
/// The language keeps something about the box outside its payload ([`GcBox::gc_note_side`]).
const GC_SIDE: u32 = 1 << 27;
/// Proven garbage that waits to be emptied: gone for every weak handle.
const GC_CONDEMNED: u32 = 1 << 26;
/// The box was made since the last look at such ones. Every box starts with it.
const GC_NEW: u32 = if cfg!(feature = "hosted") { 1 << 25 } else { 0 };
/// What stays in the scratch word between collections.
const GC_KEPT: u32 = GC_SIDE | GC_CONDEMNED | GC_NEW;
pub(crate) const MAX_GC_INDEX: usize = if GC_NEW != 0 { GC_NEW as usize - 1 } else { GC_CONDEMNED as usize - 1 };

/// The boxes that a collection is over. Any other box is alive to it, and holds from outside what it
/// refers to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    /// The candidates of a set collection.
    Set,
    /// The boxes that a [watched](Heap::keep_up) heap made since the last look at such ones.
    #[cfg(feature = "hosted")]
    Young,
    /// Those before them, but for the ones that wait to be emptied.
    #[cfg(feature = "hosted")]
    Old,
}

/// The collector's per-object scratch word. A collection can span several safe points.
/// The low bits hold an internal-reference count or a link into a compact work list.
///
/// Only the collector reads or writes it. It lives inside the payload, at
/// [`GcPayload::SCRATCH_OFFSET`], so it can use the payload's padding: the header is the
/// 8-byte JIT contract and a field after the payload would cost a whole word per object.
#[repr(transparent)]
pub struct GcScratch(Cell<u32>);

impl GcScratch {
    #[inline(always)]
    pub const fn new() -> GcScratch {
        GcScratch(Cell::new(GC_NEW))
    }
}

impl Default for GcScratch {
    fn default() -> GcScratch {
        GcScratch::new()
    }
}

/// How the collector sees edges: every reference a payload holds to another box of its heap is
/// reported through one of these (see [`GcPayload::trace`]).
pub trait Visitor<T: GcPayload> {
    /// A reference that keeps `target` alive while its holder is reachable.
    fn strong(&mut self, target: &GcBox<T>);
    /// A counted reference that never keeps `target` alive (a weak-table entry): once `target`
    /// turns out to be garbage, the holder drops it in [`GcPayload::sweep_weak`].
    fn weak(&mut self, target: &GcBox<T>);
    /// A counted reference that keeps `target` alive only while `guard` is reachable too (an
    /// ephemeron: a weak-keyed entry's value, guarded by its key).
    fn guarded(&mut self, target: &GcBox<T>, guard: &GcBox<T>);
    /// Not a reference the holder owns (not counted), but `target` stays reachable while the
    /// holder is (two handles sharing one counted reference report it once as `strong` and
    /// otherwise as `reach`).
    fn reach(&mut self, target: &GcBox<T>);
}

/// A payload type of a [`Heap`].
///
/// # Safety
/// [`GcPayload::SCRATCH_OFFSET`] must be the offset of a [`GcScratch`] field of `Self`, and
/// [`GcPayload::SLOT_SIZES`] / [`GcPayload::SLOT_ALIGN`] must describe slots that hold a
/// `GcBox<Self>` (the heap checks sizes and alignment at compile time).
pub unsafe trait GcPayload: Sized + 'static {
    /// The alignment of a `Gc<Self>` beyond its pointer's: `()`, or [`Align8`] for a language
    /// whose `Value` (`repr(u8)`) must find its handles at the 8-byte payload offset on 32-bit
    /// hosts too (the handle is then 8 bytes, the pointer first).
    type HandleAlign: Copy + 'static;
    /// Byte offset of the payload's [`GcScratch`] field.
    const SCRATCH_OFFSET: usize;
    /// Bytes per slot of each slot class, by class index (at most [`MAX_CLASSES`]). A class
    /// larger than `size_of::<GcBox<Self>>()` gives its boxes an inline tail the payload
    /// manages itself (JS keeps small objects' properties and elements there). Class 0 is
    /// conventionally the bare box.
    const SLOT_SIZES: &'static [usize] = &[core::mem::size_of::<GcBox<Self>>()];
    /// Alignment every slot start satisfies (at least `GcBox<Self>`'s; more for a tail that
    /// needs it).
    const SLOT_ALIGN: usize = core::mem::align_of::<GcBox<Self>>();
    /// Whether [`GcPayload::last_but_one`] is implemented (`Gc`'s drop tests [`WEAK_FLAG`] only
    /// then).
    const LAST_BUT_ONE: bool = false;

    /// Report the edges at positions `from..from + limit` (positions are the payload's own,
    /// e.g. property slots) and return where to resume, or `None` once every edge has been
    /// reported. Edges outside positioned storage (a prototype, call behavior) are reported
    /// with `from == 0`. The collector marks a huge object in bounded steps this way and counts
    /// with `from = 0, limit = usize::MAX`.
    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize>;

    /// Drop every reference the payload holds: it is garbage, and this breaks its cycles.
    fn clear(&mut self);

    /// Drop the weak and guarded edges reported by [`GcPayload::trace`] whose target (or guard)
    /// `is_garbage`. Runs on reachable objects only, after marking, while the garbage is held.
    fn sweep_weak(&mut self, is_garbage: impl FnMut(&GcBox<Self>) -> bool) {
        let _ = is_garbage;
    }

    /// How the collector clears a garbage box: [`GcPayload::clear`] under a mutable borrow. A
    /// [`SharedPayload`] overrides this to clear through interior mutability instead.
    #[inline]
    fn clear_box(this: &GcBox<Self>) {
        this.borrow_mut().clear();
    }

    /// How the collector sweeps a reachable weak holder: [`GcPayload::sweep_weak`] under a
    /// mutable borrow (overridden like [`GcPayload::clear_box`]).
    #[inline]
    fn sweep_weak_box(this: &GcBox<Self>, mut is_garbage: impl FnMut(&GcBox<Self>) -> bool) {
        // Only reachable holders are swept. A self-edge therefore survives.
        // Reading its mark through another handle would alias the exclusive
        // payload reference passed to sweep_weak, including its scratch word.
        this.borrow_mut()
            .sweep_weak(|target| !core::ptr::eq(this, target) && is_garbage(target));
    }

    /// Whether the boxes that die with one of these may go in any order: no code of the program runs when
    /// one does.
    const DIES_IN_ANY_ORDER: bool = false;

    /// Fast teardown of a dying payload in its box. The handles that it has of other boxes go to `later`,
    /// which drops them. Returns `false`, touching nothing, to fall back to the ordinary drop.
    ///
    /// # Safety
    /// `this` is a dying payload (strong count zero), dropped exactly once.
    #[inline(always)]
    unsafe fn drop_in_box(this: *mut Self, later: impl FnMut(Gc<Self>)) -> bool {
        let _ = (this, later);
        false
    }

    /// [`GcPayload::drop_in_box`] for what most boxes that die young are: a few words, all in the box. To be
    /// short it returns `false` for everything that needs more. A handle of what many boxes refer to, as a class,
    /// goes to `shared`.
    ///
    /// # Safety
    /// As there.
    #[inline(always)]
    unsafe fn drop_words(this: *mut Self, later: impl FnMut(Gc<Self>), shared: impl FnMut(Gc<Self>)) -> bool {
        let _ = (this, later, shared);
        false
    }

    /// Whether there are elements, which [`GcPayload::drop_words`] does not take.
    #[inline(always)]
    fn has_elements(&self) -> bool {
        false
    }

    /// [`GcPayload::drop_words`] for lists that have all their elements in the box too.
    ///
    /// # Safety
    /// As there.
    #[inline(always)]
    unsafe fn drop_elements(this: *mut Self, later: impl FnMut(Gc<Self>), shared: impl FnMut(Gc<Self>)) -> bool {
        let _ = (this, later, shared);
        false
    }

    /// Have a dying box that nothing but its owners knew of wait for the next one like it, instead of giving its slot
    /// back. It lets go of what the next one brings along, handles through `later`. The heap goes on counting it, as a
    /// box without owners. Returns `false`, touching nothing, for a box that dies. Only asked after
    /// [`Heap::have_wait`].
    ///
    /// # Safety
    /// As for [`GcPayload::drop_in_box`].
    #[inline(always)]
    unsafe fn wait(this: *mut Self, later: impl FnMut(Gc<Self>)) -> bool {
        let _ = (this, later);
        false
    }

    /// [`GcPayload::wait`] for a box that lets nothing go: `false` for every other one too.
    ///
    /// # Safety
    /// As there.
    #[inline(always)]
    unsafe fn wait_alone(this: *mut Self) -> bool {
        let _ = this;
        false
    }

    /// What [`GcPayload::wait`] lets go, for a box that got its place among those that wait already.
    ///
    /// # Safety
    /// As for [`GcPayload::drop_in_box`].
    #[inline(always)]
    unsafe fn let_go(this: *mut Self, later: impl FnMut(Gc<Self>)) {
        let _ = (this, later);
        unreachable!("no box waits")
    }

    /// Give `fetch` the addresses that the teardown of a dying payload will read, but for those of the
    /// handles that it leaves to others.
    ///
    /// # Safety
    /// `this` is a live or a dying payload.
    #[inline(always)]
    unsafe fn fetch_held(this: *const Self, fetch: impl FnMut(*const u8)) {
        let _ = (this, fetch);
    }

    /// Called (when [`GcPayload::LAST_BUT_ONE`]) as a box carrying [`WEAK_FLAG`] drops to one
    /// strong reference: JS frees a function / `.prototype` pair whose last references are
    /// each other's back-pointers this way.
    ///
    /// # Safety
    /// `this` is a live box; no count has moved since the drop that called this.
    unsafe fn last_but_one(this: *mut GcBox<Self>) {
        let _ = this;
    }

    /// Called when a box died by its count while weak references to it exist: its slot stays taken
    /// until they go. JS keeps tables of such objects by address, whose entries can go now.
    fn died(this: *const GcBox<Self>) {
        let _ = this;
    }

    /// Whether `fact` is so. It must not borrow the box.
    #[cfg(feature = "jit")]
    fn holds(&self, fact: &Fact) -> bool {
        let _ = fact;
        false
    }
}

/// A payload that is only ever accessed through shared references: every mutation goes through
/// interior mutability (`Cell` / `RefCell` fields), so its boxes hand out a plain `&T`
/// ([`GcBox::get`], no borrow-flag traffic) the way an `Rc<T>` does.
///
/// # Safety
/// Nothing may take a mutable borrow of a box of this type while a reference from
/// [`GcBox::get`] can be alive: no [`GcBox::borrow_mut`] / [`GcBox::try_borrow_mut`] and no
/// writes through [`GcBox::as_ptr`]. The type overrides [`GcPayload::clear_box`] and
/// [`GcPayload::sweep_weak_box`] so the collector does not borrow mutably either.
/// [`Gc::get_mut`] stays allowed: it needs the only handle, borrowed mutably, so no reference
/// derived from a handle can be alive; the caller must not hold it across a collection.
pub unsafe trait SharedPayload: GcPayload {}

/// The object box: an 8-byte header — `u32` strong count, `u16` weak count (with
/// [`WEAK_FLAG`]) and `u16` borrow state — followed by the payload. It doubles as the payload's
/// cell: [`GcBox::borrow`] / [`GcBox::borrow_mut`] work like `RefCell`'s, with the borrow flag
/// living in the header instead of a word of its own.
#[repr(C)]
pub struct GcBox<T> {
    strong: Cell<u32>,
    weak: Cell<u16>,
    borrow: Cell<u16>,
    value: UnsafeCell<T>,
}

/// The box under the name engines use for it as a cell.
pub type ObjCell<T> = GcBox<T>;

impl<T> GcBox<T> {
    /// The box that has the payload at `payload`.
    #[inline(always)]
    pub(crate) fn of_payload(payload: *const T) -> *const GcBox<T> {
        payload.cast::<u8>().wrapping_sub(Self::VALUE_OFFSET).cast()
    }
    /// Byte offset from a handle word (the box address) to the payload.
    pub const VALUE_OFFSET: usize = core::mem::offset_of!(GcBox<T>, value);
    /// Byte offset of the strong count (a `u32`; the JIT's inline retain / release).
    pub const STRONG_OFFSET: usize = core::mem::offset_of!(GcBox<T>, strong);
    /// Byte offset of the weak word (a `u16` with [`WEAK_FLAG`]).
    pub const WEAK_OFFSET: usize = core::mem::offset_of!(GcBox<T>, weak);
    /// Byte offset of the borrow state (a `u16`: 0 free, at least [`BORROW_MUT`] mutably borrowed, else
    /// the number of shared borrows, with [`RELIED`] and the like set on top).
    pub const BORROW_OFFSET: usize = core::mem::offset_of!(GcBox<T>, borrow);

    /// A box holding one strong reference (and the strong owners' implicit weak one), to be
    /// written into a slot from [`Heap::alloc`].
    #[inline(always)]
    pub fn new(value: T) -> GcBox<T> {
        GcBox {
            strong: Cell::new(1),
            weak: Cell::new(1),
            borrow: Cell::new(0),
            value: UnsafeCell::new(value),
        }
    }
    #[inline]
    pub fn try_borrow(&self) -> Result<Ref<'_, T>, BorrowError> {
        let b = self.borrow.get();
        if b & !KEPT >= BORROW_MAX {
            return Err(BorrowError);
        }
        self.borrow.set(b + 1);
        Ok(Ref(self))
    }
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> Ref<'_, T> {
        match self.try_borrow() {
            Ok(r) => r,
            Err(_) => borrow_panic(),
        }
    }
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_, T>, BorrowMutError> {
        let b = self.borrow.get();
        if b & !KEPT != 0 {
            return Err(BorrowMutError);
        }
        self.borrow.set(b | BORROW_MUT);
        Ok(RefMut(self))
    }
    /// Tracing needs shared access and sweeping a weak holder can need exclusive access.
    #[cfg(any(feature = "aot-array", feature = "aot-record", feature = "aot-string", feature = "aot-table"))]
    pub(crate) fn is_borrowed(&self) -> bool {
        self.borrow.get() & !KEPT != 0
    }
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        match self.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => borrow_mut_panic(),
        }
    }
    #[cfg(feature = "jit")]
    fn address(&self) -> usize {
        core::ptr::from_ref(self).cast::<()>() as usize
    }
    /// The end of an exclusive borrow of a box with a watch or facts, in which only the value at `place`
    /// changed if that is given.
    #[cold]
    #[inline(never)]
    fn changed(&self, place: Option<u32>) {
        self.borrow.set(0);
        #[cfg(feature = "jit")]
        if watch::changed(self.address(), place) {
            self.borrow.set(RELIED);
        }
        #[cfg(not(feature = "jit"))]
        let _ = place;
    }
    /// A word that reads 1 until the box is next borrowed exclusively. `None` for one that is, or
    /// that changed too often while it was watched.
    #[cfg(feature = "jit")]
    pub fn watch(&self) -> Option<Flag> {
        let b = self.borrow.get();
        if b >= BORROW_MUT {
            return None;
        }
        let flag = watch::start(self.address(), b & WATCHED != 0, b & RELIED != 0)?;
        self.borrow.set(b | WATCHED);
        Some(flag)
    }
    /// How often a fact about `place` that was relied on ended.
    #[cfg(feature = "jit")]
    pub fn ended(&self, place: u32) -> u8 {
        watch::ended(self.address(), place)
    }
    /// # Safety
    /// The returned reference must not outlive a mutable borrow of the payload.
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&T, BorrowError> {
        if self.borrow.get() >= BORROW_MUT {
            return Err(BorrowError);
        }
        Ok(&*self.value.get())
    }
    /// The payload, to be written without a borrow, if nothing borrows it and nobody is to know when it
    /// changes. (The caller upholds the borrow rules.)
    #[inline(always)]
    pub fn free_ptr(&self) -> Option<*mut T> {
        (self.borrow.get() == 0).then_some(self.value.get())
    }
    /// The payload, unchecked (the caller upholds the borrow rules).
    #[inline]
    pub fn as_ptr(&self) -> *mut T {
        self.value.get()
    }
    /// The payload of an exclusively borrowed box.
    #[inline(always)]
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
    /// The strong count.
    #[inline(always)]
    pub fn strong(&self) -> u32 {
        self.strong.get()
    }
    /// Whether nothing but its owners ever knew of the box: no weak handle, flag, borrow or watch.
    #[inline(always)]
    fn is_let_go(&self) -> bool {
        const { assert!(core::mem::offset_of!(Self, weak) % 4 == 0 && core::mem::offset_of!(Self, borrow) == core::mem::offset_of!(Self, weak) + 2) };
        // SAFETY: both halves are the box's own, and aligned as one word.
        let both = unsafe { core::ptr::from_ref(&self.weak).cast::<[u16; 2]>().read() };
        both == [1, 0]
    }
    /// Whether the box has one owner and [is let go](Self::is_let_go) but for that one.
    #[cfg(feature = "hosted")]
    #[inline(always)]
    fn is_owned_once(&self) -> bool {
        const { assert!(core::mem::offset_of!(Self, strong) == 0 && core::mem::offset_of!(Self, weak) == 4 && core::mem::offset_of!(Self, borrow) == 6) };
        let once = const {
            let ([a, b, c, d], [e, f]) = (1u32.to_ne_bytes(), 1u16.to_ne_bytes());
            u64::from_ne_bytes([a, b, c, d, e, f, 0, 0])
        };
        // SAFETY: the three counts are the box's own, and follow each other without a gap.
        unsafe { core::ptr::from_ref(self).cast::<u64>().read_unaligned() == once }
    }
    /// Whether the payload's [`WEAK_FLAG`] is set.
    #[inline(always)]
    pub fn flagged(&self) -> bool {
        self.weak.get() & WEAK_FLAG != 0
    }
    #[inline]
    pub fn set_flag(&self) {
        self.weak.set(self.weak.get() | WEAK_FLAG);
    }
    #[inline]
    pub fn clear_flag(&self) {
        self.weak.set(self.weak.get() & !WEAK_FLAG);
    }
}

impl<T: SharedPayload> GcBox<T> {
    /// The payload, shared (see [`SharedPayload`] for why no borrow flag is needed).
    #[inline(always)]
    pub fn get(&self) -> &T {
        debug_assert!(self.borrow.get() < BORROW_MUT);
        // SAFETY: a `SharedPayload` box is never mutably borrowed while this can be alive.
        unsafe { &*self.value.get() }
    }
}

impl<T: GcPayload> GcBox<T> {
    /// Have `flag` read 0 once `fact` is not so any more. `false`, with nothing done, when it is not now,
    /// when code writes there without telling, and for a box that changes too often.
    #[cfg(feature = "jit")]
    pub fn rely(&self, fact: Fact, flag: &Flag) -> bool {
        unsafe fn holds<T: GcPayload>(at: usize, fact: &Fact) -> bool {
            // SAFETY: the caller has a box there that is not borrowed exclusively.
            (*(*(at as *const GcBox<T>)).value.get()).holds(fact)
        }
        let b = self.borrow.get();
        // SAFETY: as above.
        if b >= BORROW_MUT || !unsafe { holds::<T>(self.address(), &fact) } {
            return false;
        }
        if !watch::rely(self.address(), b & RELIED != 0, fact, flag, holds::<T>) {
            return false;
        }
        self.borrow.set(b | RELIED);
        true
    }
    #[inline(always)]
    fn gc_scratch(&self) -> &Cell<u32> {
        const {
            assert!(T::SCRATCH_OFFSET % core::mem::align_of::<GcScratch>() == 0);
            assert!(
                T::SCRATCH_OFFSET + core::mem::size_of::<GcScratch>() <= core::mem::size_of::<T>()
            );
        };
        if self.borrow.get() >= BORROW_MUT {
            borrow_panic();
        }
        self.scratch_cell()
    }
    /// The scratch word whatever the borrow state: nothing but the collector's own code uses it.
    #[inline(always)]
    fn scratch_cell(&self) -> &Cell<u32> {
        // SAFETY: the payload implementation guarantees a scratch cell at this offset.
        unsafe {
            &*self
                .value
                .get()
                .cast::<u8>()
                .add(T::SCRATCH_OFFSET)
                .cast::<Cell<u32>>()
        }
    }
    /// [`GcPayload::trace`] for the collector, whose visitors borrow no box mutably.
    #[inline(always)]
    pub(crate) fn trace<V: Visitor<T>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if self.borrow.get() >= BORROW_MUT {
            borrow_panic();
        }
        // SAFETY: nothing borrows it mutably until the visit is over.
        unsafe { &*self.value.get() }.trace(from, limit, v)
    }
    /// Whether the running collection marked this box reachable.
    #[inline]
    pub fn gc_marked(&self) -> bool {
        self.gc_scratch().get() & GC_MARK != 0
    }
    #[inline]
    pub(crate) fn gc_set_mark(&self) {
        let c = self.gc_scratch();
        c.set(c.get() | GC_MARK);
    }
    #[inline]
    pub(crate) fn gc_defer_mark(&self) {
        debug_assert_ne!(GC_DEFERRED, 0);
        let c = self.gc_scratch();
        c.set(c.get() | GC_MARK | GC_DEFERRED);
    }
    #[inline]
    pub(crate) fn gc_take_deferred(&self) -> bool {
        let c = self.gc_scratch();
        let rest = c.get() & !GC_DEFERRED;
        if rest == c.get() {
            return false;
        }
        c.set(rest);
        true
    }
    /// References from other heap nodes counted by the running collection.
    #[inline]
    pub fn gc_refs(&self) -> u32 {
        self.gc_scratch().get() & MAX_GC_INDEX as u32
    }
    /// Whether the running collection is over an explicit set
    /// ([`collect_set`](crate::collect::collect_set)) that holds this box.
    #[inline]
    pub fn gc_in_set(&self) -> bool {
        self.gc_scratch().get() & GC_IN_SET != 0
    }
    #[inline(always)]
    pub(crate) fn gc_within(&self, scope: Scope) -> bool {
        match scope {
            Scope::All => true,
            Scope::Set => self.gc_in_set(),
            #[cfg(feature = "hosted")]
            Scope::Young => self.gc_new(),
            #[cfg(feature = "hosted")]
            Scope::Old => self.gc_scratch().get() & (GC_NEW | GC_CONDEMNED) == 0,
        }
    }
    /// Keep the slot of this box taken, for a list of plain pointers to what may die meanwhile.
    /// [`WeakGc::held`] is the way back.
    #[cfg(feature = "hosted")]
    #[inline(always)]
    pub(crate) fn hold_slot(&self) {
        weak_bump(self);
    }
    #[inline]
    pub(crate) fn gc_enter_set(&self) {
        let c = self.gc_scratch();
        c.set(c.get() & GC_KEPT | GC_IN_SET);
    }
    #[inline]
    pub(crate) fn gc_add_ref(&self) {
        let c = self.scratch_cell();
        let v = c.get();
        // A saturated count is a lower bound, which can only keep extra roots.
        // Never carry into the set or mark bits.
        if v & (MAX_GC_INDEX as u32) != MAX_GC_INDEX as u32 {
            c.set(v + 1);
        }
    }
    /// Reuse the count after the root test. The compact collector stores a
    /// one-based work list index here, then a weak-holder flag after tracing.
    #[inline]
    pub(crate) fn gc_set_index(&self, index: usize, marked: bool) {
        debug_assert!(index <= MAX_GC_INDEX);
        let mark_bit = if marked { GC_MARK } else { 0 };
        let c = self.gc_scratch();
        c.set(c.get() & GC_KEPT | GC_IN_SET | mark_bit | index as u32);
    }
    #[inline]
    pub(crate) fn gc_reset(&self) {
        self.gc_finish_trial(false);
    }
    #[inline]
    pub(crate) fn gc_survived(&self) -> bool {
        self.gc_scratch().get() & GC_SURVIVED != 0
    }
    /// Count a reference as [`GcBox::gc_add_ref`] does, unless the box survived a trial and `recent` leaves such ones
    /// out. One that is mutably borrowed is left alone.
    #[inline(always)]
    pub(crate) fn gc_add_ref_of(&self, recent: bool) {
        if self.borrow.get() < BORROW_MUT && !(recent && self.scratch_cell().get() & GC_SURVIVED != 0) {
            self.gc_add_ref();
        }
    }
    /// Whether the box is one of the set and has no mark, so that it is garbage once all marks are there.
    #[inline(always)]
    pub(crate) fn gc_unmarked(&self) -> bool {
        self.scratch_cell().get() & (GC_IN_SET | GC_MARK) == GC_IN_SET
    }
    #[inline]
    pub(crate) fn gc_finish_trial(&self, survived: bool) {
        let c = self.gc_scratch();
        c.set(c.get() & GC_KEPT | if survived { GC_SURVIVED } else { 0 });
    }
    /// Tell the collector that the language's tables have edges or entries of this box, so that it
    /// asks for them ([`GcBox::gc_side`]). There is no way back: the tables are asked, not trusted.
    #[inline]
    pub fn gc_note_side(&self) {
        let c = self.scratch_cell();
        c.set(c.get() | GC_SIDE);
    }
    #[inline]
    pub fn gc_side(&self) -> bool {
        self.gc_scratch().get() & GC_SIDE != 0
    }
}

#[cfg(feature = "hosted")]
impl<T: GcPayload> GcBox<T> {
    #[inline]
    pub(crate) fn gc_condemn(&self) {
        let c = self.gc_scratch();
        c.set(c.get() | GC_CONDEMNED);
    }
    #[inline]
    pub(crate) fn gc_condemned(&self) -> bool {
        self.gc_scratch().get() & GC_CONDEMNED != 0
    }
    #[inline(always)]
    pub(crate) fn gc_new(&self) -> bool {
        self.scratch_cell().get() & GC_NEW != 0
    }
    /// [`GcBox::gc_reset`] of a box that is not new any more.
    #[inline(always)]
    pub(crate) fn gc_end_new(&self) {
        let c = self.scratch_cell();
        c.set(c.get() & GC_KEPT & !GC_NEW);
    }
    /// Whether it is one of the new boxes, and has no mark.
    #[inline(always)]
    fn gc_new_unmarked(&self) -> bool {
        self.scratch_cell().get() & (GC_NEW | GC_MARK) == GC_NEW
    }
    /// Remember a number of the box's own in place of its count, outside any collection.
    #[inline]
    pub(crate) fn gc_note_index(&self, index: usize) {
        debug_assert!(index <= MAX_GC_INDEX);
        let c = self.gc_scratch();
        c.set(c.get() & GC_KEPT | index as u32);
    }
}

/// Have the box at `p`, which may be gone, in the cache soon.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(crate) fn fetch_at<T: GcPayload>(p: *const GcBox<T>) {
    slab::prefetch_box(p);
}

/// The same of what the payload of `b`, which is there, holds outside it.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(crate) fn fetch_held<T: GcPayload>(b: &GcBox<T>) {
    // SAFETY: a live box.
    unsafe { T::fetch_held(b.value.get(), |held| slab::prefetch(held)) };
}

/// Whether `b` is as good as dead to a weak handle: it died, or it is garbage that is not emptied yet.
#[inline]
fn weakly_dead<T: GcPayload>(b: &GcBox<T>) -> bool {
    b.strong.get() == 0 || b.scratch_cell().get() & GC_CONDEMNED != 0
}

#[cold]
#[inline(never)]
#[track_caller]
fn borrow_panic() -> ! {
    panic!("object already mutably borrowed")
}
#[cold]
#[inline(never)]
#[track_caller]
fn borrow_mut_panic() -> ! {
    panic!("object already borrowed")
}

/// Returned by [`GcBox::try_borrow`] when the payload is mutably borrowed.
#[derive(Debug)]
pub struct BorrowError;
/// Returned by [`GcBox::try_borrow_mut`] when the payload is borrowed.
#[derive(Debug)]
pub struct BorrowMutError;

/// A shared borrow of a payload, released on drop.
pub struct Ref<'a, T>(&'a GcBox<T>);
/// A mutable borrow of a payload, released on drop.
pub struct RefMut<'a, T>(&'a GcBox<T>);

impl<T> core::ops::Deref for Ref<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        unsafe { &*self.0.value.get() }
    }
}
impl<T> Drop for Ref<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.borrow.set(self.0.borrow.get() - 1);
    }
}
impl<T> core::ops::Deref for RefMut<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        unsafe { &*self.0.value.get() }
    }
}
impl<T> core::ops::DerefMut for RefMut<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.0.value.get() }
    }
}
impl<T> Drop for RefMut<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.0.borrow.get() == BORROW_MUT {
            self.0.borrow.set(0);
        } else {
            self.0.changed(None);
        }
    }
}
impl<T> RefMut<'_, T> {
    /// End a borrow in which nothing changed but the value at `place`, a part of the payload as facts
    /// about it number them. Whether anything about the box was taken for given.
    #[inline(always)]
    pub fn wrote(self, place: u32) -> bool {
        let this = core::mem::ManuallyDrop::new(self);
        let relied = this.0.borrow.get() != BORROW_MUT;
        if relied {
            this.0.changed(Some(place));
        } else {
            this.0.borrow.set(0);
        }
        relied
    }
}

/// A counted handle to a heap object (one pointer). Semantics match `Rc`: the strong owners
/// collectively hold one implicit weak count, the payload drops when `strong` reaches zero and
/// the slot is freed when `weak` does.
#[cfg_attr(target_pointer_width = "64", repr(transparent))]
#[cfg_attr(not(target_pointer_width = "64"), repr(C))]
pub struct Gc<T: GcPayload>(
    NonNull<GcBox<T>>,
    #[cfg(not(target_pointer_width = "64"))] [T::HandleAlign; 0],
);

/// See [`GcPayload::HandleAlign`].
#[derive(Clone, Copy)]
#[repr(align(8))]
pub struct Align8;

impl<T: GcPayload> Gc<T> {
    #[inline(always)]
    const fn of(p: NonNull<GcBox<T>>) -> Gc<T> {
        #[cfg(target_pointer_width = "64")]
        return Gc(p);
        #[cfg(not(target_pointer_width = "64"))]
        Gc(p, [])
    }
    #[inline(always)]
    fn inner(&self) -> &GcBox<T> {
        unsafe { self.0.as_ref() }
    }
    #[inline]
    pub fn ptr_eq(a: &Gc<T>, b: &Gc<T>) -> bool {
        a.0 == b.0
    }
    /// Where the heap of `this` lists the free slots like its own.
    pub fn slot_source(this: &Gc<T>) -> SlotSource {
        // SAFETY: the handle keeps its slot.
        unsafe { slab::source_of(Self::as_ptr(this)) }
    }
    /// The address of the box — stable for the object's lifetime, usable as an identity.
    #[inline]
    pub fn as_ptr(this: &Gc<T>) -> *const GcBox<T> {
        this.0.as_ptr()
    }
    /// The handle word (the box address; the JIT's layout offsets are relative to it).
    #[inline]
    pub fn word(this: &Gc<T>) -> usize {
        this.0.as_ptr() as usize
    }
    #[inline]
    pub fn downgrade(this: &Gc<T>) -> WeakGc<T> {
        weak_bump(this.inner());
        WeakGc(this.0)
    }
    #[inline]
    pub fn strong_count(this: &Gc<T>) -> usize {
        this.inner().strong.get() as usize
    }
    /// Consume the handle into a raw box pointer (see [`Gc::from_raw`]).
    #[inline]
    pub fn into_raw(this: Gc<T>) -> *const GcBox<T> {
        let p = Gc::as_ptr(&this);
        core::mem::forget(this);
        p
    }
    /// # Safety
    /// `ptr` must come from [`Gc::into_raw`] (or [`Gc::as_ptr`] with a matching strong count),
    /// or be a freshly written box from [`Heap::alloc`] (whose one strong count it takes).
    #[inline]
    pub unsafe fn from_raw(ptr: *const GcBox<T>) -> Gc<T> {
        Gc::of(NonNull::new_unchecked(ptr as *mut GcBox<T>))
    }
    /// # Safety
    /// `ptr` must point at a live box obtained from [`Gc::as_ptr`] / [`Gc::into_raw`].
    #[inline]
    pub unsafe fn increment_strong_count(ptr: *const GcBox<T>) {
        strong_bump(&*ptr);
    }
    /// # Safety
    /// As [`Gc::increment_strong_count`], and the count being released must be owned.
    #[inline]
    pub unsafe fn decrement_strong_count(ptr: *const GcBox<T>) {
        drop(Gc::from_raw(ptr));
    }
    #[inline]
    pub fn get_mut(this: &mut Gc<T>) -> Option<&mut GcBox<T>> {
        let b = this.inner();
        if b.strong.get() == 1 && b.weak.get() == 1 {
            Some(unsafe { &mut *this.0.as_ptr() })
        } else {
            None
        }
    }
}

impl<T: GcPayload> Clone for Gc<T> {
    #[inline]
    fn clone(&self) -> Gc<T> {
        strong_bump(self.inner());
        Gc::of(self.0)
    }
}

impl<T: GcPayload> Gc<T> {
    /// Whether dropping this handle does no more than [`Gc::give_back`].
    #[inline(always)]
    pub fn is_loose(&self) -> bool {
        let b = self.inner();
        let s = b.strong.get();
        s.wrapping_sub(2) < STRONG_STICKY - 2 && !(T::LAST_BUT_ONE && s == 2 && b.weak.get() & WEAK_FLAG != 0)
    }

    /// Give back the count of this [loose](Gc::is_loose) handle, which must be forgotten after.
    #[inline(always)]
    pub fn give_back(&self) {
        let b = self.inner();
        b.strong.set(b.strong.get() - 1);
    }

    /// Count the handle once more, for a copy of its bits.
    #[inline(always)]
    pub fn share(&self) {
        strong_bump(self.inner());
    }
}

impl<T: GcPayload> Drop for Gc<T> {
    #[inline]
    fn drop(&mut self) {
        let b = self.inner();
        let s = b.strong.get();
        // One compare for both rare counts: the last reference (1) and a sticky count.
        if s.wrapping_sub(2) >= STRONG_STICKY - 2 {
            unsafe { drop_last(self.0) };
            return;
        }
        b.strong.set(s - 1);
        if T::LAST_BUT_ONE && s == 2 && b.weak.get() & WEAK_FLAG != 0 {
            unsafe { T::last_but_one(self.0.as_ptr()) };
        }
    }
}

/// The release of a handle whose count is 1 (the object dies) or sticky (nothing happens). It is zero where a box that
/// [waits](GcPayload::wait) died in the teardown under way, and what still referred to it goes after it.
#[cold]
#[inline(never)]
unsafe fn drop_last<T: GcPayload>(p: NonNull<GcBox<T>>) {
    let b = p.as_ref();
    if b.strong.get() == 1 {
        b.strong.set(0);
        die(p);
    }
}

/// Tear down the box `p`, whose count just reached zero.
///
/// # Safety
/// `p` is such a box, and nobody else does that.
#[inline(always)]
pub unsafe fn die<T: GcPayload>(p: NonNull<GcBox<T>>) {
    if (*p.as_ref().value.get()).has_elements() {
        die_as::<T, true>(p)
    } else {
        die_as::<T, false>(p)
    }
}

#[inline(never)]
unsafe fn die_as<T: GcPayload, const LISTS: bool>(p: NonNull<GcBox<T>>) {
    if !die_quickly::<T, LISTS>(p) {
        die_slow(p);
    }
}

/// Drop a box that has all it owns in itself, with LISTS one with elements. `false`: it is another one.
///
/// # Safety
/// As for [`die`].
#[inline(always)]
unsafe fn die_quickly<T: GcPayload, const LISTS: bool>(p: NonNull<GcBox<T>>) -> bool {
    #[cfg(feature = "hosted")]
    {
        let b = &*p.as_ptr();
        if !T::DIES_IN_ANY_ORDER || !b.is_let_go() {
            return false;
        }
        let mut first: *mut GcBox<T> = core::ptr::null_mut();
        let later = |held: Gc<T>| {
            let held = Gc::into_raw(held).cast_mut();
            if first.is_null() {
                first = held;
            } else {
                slab::teardown(p.as_ptr()).wait(NonNull::new_unchecked(held));
            }
        };
        let this = b.value.get();
        if !(if LISTS { T::drop_elements(this, later, drop) } else { T::drop_words(this, later, drop) }) {
            return false;
        }
        let teardown = slab::teardown(p.as_ptr());
        slab::note_dead(p.as_ptr());
        slab::free(p.as_ptr());
        if let Some(first) = NonNull::new(first) {
            teardown.go_on(first);
        }
        true
    }
    #[cfg(not(feature = "hosted"))]
    {
        let _ = p;
        false
    }
}

#[inline(never)]
unsafe fn die_slow<T: GcPayload>(p: NonNull<GcBox<T>>) {
    drop_slow(p);
}

impl<T: GcPayload> core::ops::Deref for Gc<T> {
    type Target = GcBox<T>;
    #[inline]
    fn deref(&self) -> &GcBox<T> {
        self.inner()
    }
}

/// Nesting of [`drop_slow`] beyond which a dying object's teardown is queued rather than run in
/// place, so freeing a deeply nested structure (`a = [a]` a million times) takes bounded native
/// stack.
#[cfg(feature = "hosted")]
const DROP_NEST: u32 = match PROFILE {
    Profile::Standard => 64,
    Profile::Embedded => 16,
    Profile::Minimal => 4,
};

/// A queued teardown: the box and its payload type's [`drop_box`].
#[cfg(feature = "hosted")]
type PendingDrop = (NonNull<u8>, unsafe fn(NonNull<u8>));

#[cfg(feature = "hosted")]
thread_local! {
    /// How many are running, and whether `DROP_PENDING` may be non-empty, so the outermost drop skips the
    /// queue (a thread-local with a destructor) in the common case.
    static DROPPING: (Cell<u32>, Cell<bool>) = const { (Cell::new(0), Cell::new(false)) };
    static DROP_PENDING: RefCell<Vec<PendingDrop>> = const { RefCell::new(Vec::new()) };
}

#[inline(always)]
#[cfg(feature = "hosted")]
unsafe fn drop_slow<T: GcPayload>(p: NonNull<GcBox<T>>) {
    if T::DIES_IN_ANY_ORDER {
        return slab::teardown(p.as_ptr()).run(p);
    }
    DROPPING.with(|(depth, queued)| drop_nested(p, depth, queued));
}

#[inline(always)]
#[cfg(feature = "hosted")]
unsafe fn drop_nested<T: GcPayload>(p: NonNull<GcBox<T>>, running: &Cell<u32>, queued: &Cell<bool>) {
    let depth = running.get();
    // During thread teardown the queue may be gone: fall back to dropping in place.
    if depth >= DROP_NEST
        && DROP_PENDING
            .try_with(|q| q.borrow_mut().push((p.cast(), drop_box_erased::<T>)))
            .is_ok()
    {
        queued.set(true);
        return;
    }
    running.set(depth + 1);
    drop_box(p, drop);
    if depth == 0 && queued.get() {
        while let Some((q, f)) = DROP_PENDING
            .try_with(|q| q.borrow_mut().pop())
            .ok()
            .flatten()
        {
            f(q);
        }
        queued.set(false);
    }
    running.set(depth);
}

#[cfg(feature = "hosted")]
unsafe fn drop_box_erased<T: GcPayload>(p: NonNull<u8>) {
    drop_box::<T>(p.cast(), drop);
}

/// The boxes of a heap whose holder died: handles that are to be dropped, and dead boxes (their count is
/// zero) to tear down.
///
/// Each is likely to be anywhere in memory. The next ones are fetched while they wait.
#[cfg(feature = "hosted")]
pub(crate) struct Teardown<T> {
    running: Cell<bool>,
    next: [Cell<*mut GcBox<T>>; AHEAD],
    first: Cell<usize>,
    count: Cell<usize>,
    /// Those that `next` had no room for.
    waiting: core::cell::UnsafeCell<Vec<NonNull<GcBox<T>>>>,
}

/// How many boxes are fetched at a time.
#[cfg(feature = "hosted")]
const AHEAD: usize = 32;

#[cfg(feature = "hosted")]
impl<T> Teardown<T> {
    pub(crate) const fn new() -> Teardown<T> {
        Teardown {
            running: Cell::new(false),
            next: [const { Cell::new(core::ptr::null_mut()) }; AHEAD],
            first: Cell::new(0),
            count: Cell::new(0),
            waiting: core::cell::UnsafeCell::new(Vec::new()),
        }
    }
}

#[cfg(feature = "hosted")]
impl<T: GcPayload> Teardown<T> {
    /// Room that stays for the next time.
    const KEPT: usize = 4096;

    #[inline(always)]
    unsafe fn wait(&self, p: NonNull<GcBox<T>>) {
        let n = self.count.get();
        if n == AHEAD {
            // SAFETY: no reference to the list is held while other code runs.
            return (*self.waiting.get()).push(p);
        }
        slab::prefetch_box(p.as_ptr());
        self.next[(self.first.get() + n) % AHEAD].set(p.as_ptr());
        self.count.set(n + 1);
    }

    /// The box whose turn it is.
    #[inline(always)]
    unsafe fn take(&self) -> Option<NonNull<GcBox<T>>> {
        let n = self.count.get();
        if n == 0 {
            return None;
        }
        let at = self.first.get();
        let p = self.next[at % AHEAD].get();
        if n > AHEAD / 2 {
            // Arrived by now, unlike what it refers to.
            let later = self.next[(at + AHEAD / 2) % AHEAD].get();
            T::fetch_held((*later).value.get(), |held| slab::prefetch(held));
        }
        self.first.set((at + 1) % AHEAD);
        self.count.set(n - 1);
        if n == AHEAD {
            // SAFETY: as in `wait`.
            let waiting = &mut *self.waiting.get();
            match waiting.pop() {
                Some(more) => self.wait(more),
                None if waiting.capacity() > Self::KEPT => *waiting = Vec::new(),
                None => {}
            }
        }
        Some(NonNull::new_unchecked(p))
    }

    /// Tear down the box `p`, whose count just reached zero, and what dies with it.
    ///
    /// # Safety
    /// `p` is a box of the heap that this is of.
    #[inline(always)]
    unsafe fn run(&self, p: NonNull<GcBox<T>>) {
        if self.running.replace(true) {
            return self.wait(p);
        }
        drop_box(p, |held| self.wait(NonNull::new_unchecked(Gc::into_raw(held).cast_mut())));
        self.finish(None);
    }

    /// Tear down `first` and what waits, unless that is under way: then it waits, too.
    #[inline(never)]
    unsafe fn go_on(&self, first: NonNull<GcBox<T>>) {
        if self.running.replace(true) {
            return self.wait(first);
        }
        self.finish(Some(first));
    }

    /// See [`bury_all`].
    unsafe fn bury(&self, dead: &mut Vec<Gc<T>>, waits: impl FnMut(&GcBox<T>) -> bool) {
        let running = self.running.replace(true);
        bury_all(dead, waits);
        if !running {
            self.finish(None);
        }
    }

    /// Tear down `next` and what waits, and what dies with it.
    #[inline(always)]
    unsafe fn finish(&self, first: Option<NonNull<GcBox<T>>>) {
        let later = |held: Gc<T>| self.wait(NonNull::new_unchecked(Gc::into_raw(held).cast_mut()));
        let mut now = first;
        loop {
            let p = match now {
                Some(p) => p,
                None => match self.take() {
                    Some(p) => p,
                    None => break,
                },
            };
            let mut next = None;
            let b = p.as_ref();
            if b.is_owned_once() {
                b.strong.set(0);
                // Where nothing else waits, there is no use in having the one that comes next wait.
                let on = |held: Gc<T>| {
                    if next.is_none() && self.count.get() == 0 {
                        next = NonNull::new(Gc::into_raw(held).cast_mut());
                    } else {
                        later(held);
                    }
                };
                if T::drop_words(b.value.get(), on, drop) {
                    slab::note_dead(p.as_ptr());
                    slab::free(p.as_ptr());
                } else {
                    drop_value(p, later);
                    drop_slot(p);
                }
            } else {
                match b.strong.get() {
                    0 => drop_box(p, later),
                    1 => {
                        b.strong.set(0);
                        drop_box(p, later);
                    }
                    _ => drop(Gc::of(p)),
                }
            }
            now = next;
        }
        self.running.set(false);
    }
}

/// Tears down the garbage that a collection comes past, where that is little work. Meanwhile, and until
/// [`Reaper::end`], other boxes that die wait for it.
#[cfg(feature = "hosted")]
pub(crate) struct Reaper<'a, T: GcPayload> {
    teardown: &'a Teardown<T>,
    freed: slab::Freed<T>,
    /// Who is to tear down what waits.
    first: bool,
}

#[cfg(feature = "hosted")]
impl<'a, T: GcPayload> Reaper<'a, T> {
    /// Boxes of `heap` may die in any order.
    pub(crate) fn new(heap: &'a Heap<T>) -> Reaper<'a, T> {
        assert!(T::DIES_IN_ANY_ORDER);
        let teardown = heap.slab.teardown();
        Reaper { teardown, freed: slab::Freed::new(), first: !teardown.running.replace(true) }
    }

    /// Tear down and free the box `p` if all it has is in it and nobody else knows of it. The handles that it has of
    /// new boxes without a mark are forgotten.
    ///
    /// # Safety
    /// It is garbage, as are all those.
    #[inline(always)]
    pub(crate) unsafe fn take(&mut self, p: *const GcBox<T>) -> bool {
        let b = &*p;
        if !b.is_let_go() || b.scratch_cell().get() & GC_SIDE != 0 {
            return false;
        }
        let let_go = |held: Gc<T>| if held.gc_new_unmarked() { core::mem::forget(held) } else { drop(held) };
        if !T::drop_words(b.value.get(), let_go, let_go) {
            return false;
        }
        self.freed.add(p.cast_mut());
        true
    }

    /// `rest` is the garbage that [`Reaper::take`] left. Nothing else has died, and nothing was made, since the first
    /// of it was found.
    pub(crate) fn end(self, rest: &mut Vec<Gc<T>>) {
        drop(self.freed);
        bury(rest, |_| false);
        if self.first {
            // SAFETY: what waits are boxes of this heap.
            unsafe { self.teardown.finish(None) };
        }
    }
}

/// Empty and free the boxes `garbage`, which nothing refers to but these handles and they themselves. Those that
/// `waits` accepts have a place where they [wait](GcPayload::wait).
pub(crate) fn bury<T: GcPayload>(garbage: &mut Vec<Gc<T>>, waits: impl FnMut(&GcBox<T>) -> bool) {
    match garbage.first() {
        // SAFETY: a box of a heap, whose teardown lives as long.
        #[cfg(feature = "hosted")]
        Some(first) if T::DIES_IN_ANY_ORDER => unsafe { slab::teardown(first.0.as_ptr()).bury(garbage, waits) },
        // SAFETY: as there.
        #[cfg(not(feature = "hosted"))]
        Some(first) if T::DIES_IN_ANY_ORDER => unsafe { single::during(first.0, || bury_all(garbage, waits)) },
        _ => garbage.drain(..).for_each(|node| T::clear_box(&node)),
    }
}

/// The end of a trial over the boxes `set`: with those that have a mark it notes whether they `survived`, and the
/// others go as in [`bury`].
#[cfg_attr(feature = "hosted", allow(dead_code))]
pub(crate) fn settle<T: GcPayload>(set: &mut Vec<Gc<T>>, survived: bool, waits: impl FnMut(&GcBox<T>) -> bool) {
    #[cfg(not(feature = "hosted"))]
    if let Some(first) = set.first().filter(|_| T::DIES_IN_ANY_ORDER) {
        let lives = |b: &GcBox<T>| {
            let marked = b.gc_marked();
            if marked { b.gc_finish_trial(survived); }
            marked
        };
        // SAFETY: a box of a heap. Without a mark they are garbage.
        return unsafe { single::during(first.0, || tear_down(set, GcBox::gc_unmarked, lives, waits)) };
    }
    set.retain(|node| {
        let dead = !node.gc_marked();
        node.gc_finish_trial(survived && !dead);
        dead
    });
    bury(set, waits);
}

/// Tear down the boxes `dead`, which nothing refers to but these handles and they themselves. What else dies is
/// left to the teardown under way.
///
/// # Safety
/// That is so, there is one, and they may die in any order.
unsafe fn bury_all<T: GcPayload>(dead: &mut Vec<Gc<T>>, waits: impl FnMut(&GcBox<T>) -> bool) {
    // No reference of one to another is counted down.
    dead.iter().for_each(|b| b.strong.set(STRONG_STICKY));
    tear_down(dead, |b| matches!(b.strong.get(), 0 | STRONG_STICKY), |_| false, waits);
}

/// Tear down those of the boxes `set` that `lives` does not accept, which nothing refers to but these handles and they
/// themselves, and let go of the others. What else dies is left to the teardown under way.
///
/// # Safety
/// That is so, there is one, and they may die in any order. `dead` accepts exactly the same ones, also after `lives`
/// saw them and while they are torn down: those that `waits` accepts have no owner then, and all others are sticky. The
/// scratch of those that wait is as the trial left it.
#[inline(always)]
unsafe fn tear_down<T: GcPayload>(
    set: &mut Vec<Gc<T>>,
    dead: impl Fn(&GcBox<T>) -> bool,
    lives: impl Fn(&GcBox<T>) -> bool,
    mut waits: impl FnMut(&GcBox<T>) -> bool,
) {
    let (first, count) = (set.as_mut_ptr(), set.len());
    set.set_len(0);
    let later = |held: Gc<T>| if dead(&held) { core::mem::forget(held) } else { drop(held) };
    // Others may still ask whether one is dead, so it says so until all are torn down. Those with weak handles gather
    // at the front.
    let mut known = 0;
    for i in 0..count {
        let b = core::mem::ManuallyDrop::new(first.add(i).read());
        if lives(&b) {
            drop(core::mem::ManuallyDrop::into_inner(b));
            continue;
        }
        // A payload that is not plain may let go of it after this.
        b.strong.set(STRONG_STICKY);
        let value = b.value.get();
        if b.is_let_go() {
            if waits(&b) {
                b.strong.set(0);
                T::let_go(value, later);
                continue;
            }
            if !T::drop_words(value, later, drop) {
                drop_value(b.0, later);
            }
        } else {
            drop_value(b.0, later);
            if b.weak.get() & WEAK_MASK != 1 {
                first.add(known).write(Gc::of(b.0));
                known += 1;
                continue;
            }
        }
        slab::note_dead(b.0.as_ptr());
        slab::free(b.0.as_ptr());
    }
    for i in 0..known {
        let b = core::mem::ManuallyDrop::new(first.add(i).read());
        b.strong.set(0);
        b.gc_reset();
        drop_slot(b.0);
    }
}

#[inline(always)]
unsafe fn drop_box<T: GcPayload>(p: NonNull<GcBox<T>>, mut later: impl FnMut(Gc<T>)) {
    let b = &*p.as_ptr();
    if b.is_let_go() && T::drop_words(b.value.get(), &mut later, drop) {
        slab::note_dead(p.as_ptr());
        return slab::free(p.as_ptr());
    }
    drop_value(p, later);
    drop_slot(p);
}

#[inline(always)]
unsafe fn drop_value<T: GcPayload>(p: NonNull<GcBox<T>>, later: impl FnMut(Gc<T>)) {
    let value = (*p.as_ptr()).value.get();
    if !T::drop_in_box(value, later) {
        core::ptr::drop_in_place(value);
    }
}

/// Free the slot of a dead box whose value was dropped, unless weak handles refer to it.
#[inline(always)]
unsafe fn drop_slot<T: GcPayload>(p: NonNull<GcBox<T>>) {
    // The live count sits behind the chunk header, so a drop needs no thread-local lookup.
    slab::note_dead(p.as_ptr());
    // Release the strong owners' implicit weak reference. The payload flag lives in the weak
    // word; clearing it here lets the count reach zero (the slot's free mark).
    let b = &*p.as_ptr();
    let w = b.weak.get() & WEAK_MASK;
    if w == WEAK_MASK {
        b.weak.set(WEAK_MASK);
    } else if w == 1 {
        slab::free(p.as_ptr());
    } else {
        b.weak.set(w - 1);
        T::died(p.as_ptr());
    }
}

#[inline(always)]
fn strong_bump<T>(b: &GcBox<T>) {
    let s = b.strong.get();
    b.strong.set(s + (s != STRONG_STICKY) as u32);
}

#[inline(always)]
fn weak_bump<T>(b: &GcBox<T>) {
    let w = b.weak.get();
    if w & WEAK_MASK != WEAK_MASK {
        b.weak.set(w + 1);
    }
}

/// A non-owning [`Gc`]: upgrades while the object is alive. `WeakGc::new()` holds a dangling
/// sentinel (never dereferenced), as `alloc::rc::Weak::new` does.
#[repr(transparent)]
pub struct WeakGc<T: GcPayload>(NonNull<GcBox<T>>);

const WEAK_DANGLING: usize = usize::MAX;

impl<T: GcPayload> WeakGc<T> {
    #[inline]
    pub fn new() -> WeakGc<T> {
        let sentinel = core::ptr::without_provenance_mut(WEAK_DANGLING);
        WeakGc(NonNull::new(sentinel).unwrap())
    }
    /// # Safety
    /// The slot of the box `p` is held for this handle ([`GcBox::hold_slot`]).
    #[cfg(feature = "hosted")]
    #[inline(always)]
    pub(crate) unsafe fn held(p: *const GcBox<T>) -> WeakGc<T> {
        WeakGc(NonNull::new_unchecked(p.cast_mut()))
    }
    #[inline]
    fn inner(&self) -> Option<&GcBox<T>> {
        if self.0.as_ptr().addr() == WEAK_DANGLING {
            None
        } else {
            Some(unsafe { self.0.as_ref() })
        }
    }
    #[inline]
    pub fn upgrade(&self) -> Option<Gc<T>> {
        let b = self.inner()?;
        if weakly_dead(b) {
            return None;
        }
        strong_bump(b);
        Some(Gc::of(self.0))
    }
    #[inline]
    pub fn as_ptr(&self) -> *const GcBox<T> {
        self.0.as_ptr()
    }
    #[inline]
    pub fn ptr_eq(&self, other: &WeakGc<T>) -> bool {
        self.0 == other.0
    }
    #[inline]
    pub fn strong_count(&self) -> usize {
        self.inner().map_or(0, |b| if weakly_dead(b) { 0 } else { b.strong.get() as usize })
    }
}

impl<T: GcPayload> Clone for WeakGc<T> {
    #[inline]
    fn clone(&self) -> WeakGc<T> {
        if let Some(b) = self.inner() {
            weak_bump(b);
        }
        WeakGc(self.0)
    }
}

impl<T: GcPayload> Drop for WeakGc<T> {
    #[inline]
    fn drop(&mut self) {
        let Some(b) = self.inner() else { return };
        let w = b.weak.get();
        if w & WEAK_MASK == WEAK_MASK {
            return;
        }
        b.weak.set(w - 1);
        if w == 1 {
            unsafe { slab::free(self.0.as_ptr()) };
        }
    }
}

impl<T: GcPayload> Default for WeakGc<T> {
    fn default() -> WeakGc<T> {
        WeakGc::new()
    }
}

/// The live-object count of one heap. Only the thread currently running on the heap writes it,
/// so a relaxed load and store (no read-modify-write) keep the allocation path as cheap as a
/// plain cell while another thread may read it.
#[cfg(feature = "hosted")]
pub struct LiveCount(AtomicI64);

/// A standalone heap has one owner and no cross-thread readers.
#[cfg(not(feature = "hosted"))]
pub type LiveCount = Cell<i64>;

#[cfg(feature = "hosted")]
impl LiveCount {
    pub const fn new(value: i64) -> Self {
        Self(AtomicI64::new(value))
    }
    #[inline(always)]
    pub fn get(&self) -> i64 {
        self.0.load(Relaxed)
    }
    #[inline(always)]
    pub fn set(&self, value: i64) {
        self.0.store(value, Relaxed)
    }
    pub fn replace(&self, value: i64) -> i64 {
        self.0.swap(value, Relaxed)
    }
}

#[cfg(feature = "hosted")]
impl Default for LiveCount {
    fn default() -> Self {
        Self::new(0)
    }
}

/// O(1) counters of one heap, written by its owner. In hosted builds, other
/// threads can read them through [`HeapStats`]. A handle outliving the heap
/// keeps only the counters alive.
pub struct RealmCounters {
    /// How many more objects there can be before there are `due`.
    left: LiveCount,
    /// The count of live objects that makes a step of the collector due ([`Heap::poll_at`]).
    due: LiveCount,
    /// The address of the slab's marks for new boxes, and the bits that are left of the number of one.
    #[cfg(feature = "hosted")]
    marks: LiveCount,
    #[cfg(feature = "hosted")]
    mark_bits: LiveCount,
    /// Slab chunks mapped for this heap (each [`CHUNK_BYTES`] of address space).
    #[cfg(feature = "hosted")]
    chunks: AtomicUsize,
    #[cfg(not(feature = "hosted"))]
    chunks: Cell<usize>,
    /// Wall time coroutine bodies ran on pooled workers while the heap's own thread waited.
    #[cfg(feature = "hosted")]
    coroutine_nanos: AtomicU64,
    #[cfg(not(feature = "hosted"))]
    coroutine_nanos: Cell<u64>,
}

impl Default for RealmCounters {
    fn default() -> Self {
        RealmCounters {
            left: LiveCount::new(Self::NEVER),
            due: LiveCount::new(Self::NEVER),
            #[cfg(feature = "hosted")]
            marks: LiveCount::new(0),
            #[cfg(feature = "hosted")]
            mark_bits: LiveCount::new(0),
            chunks: Default::default(),
            coroutine_nanos: Default::default(),
        }
    }
}

impl RealmCounters {
    pub(crate) const LEFT: usize = core::mem::offset_of!(RealmCounters, left);
    pub(crate) const DUE: usize = core::mem::offset_of!(RealmCounters, due);
    #[cfg(feature = "hosted")]
    pub(crate) const MARKS: usize = core::mem::offset_of!(RealmCounters, marks);
    #[cfg(feature = "hosted")]
    pub(crate) const MARK_BITS: usize = core::mem::offset_of!(RealmCounters, mark_bits);
    /// More objects than there ever are.
    pub(crate) const NEVER: i64 = 1 << 62;

    /// How many objects are alive.
    #[inline(always)]
    pub fn live(&self) -> i64 {
        self.due.get() - self.left()
    }
    #[inline(always)]
    pub(crate) fn left(&self) -> i64 {
        self.left.get()
    }
    /// There are `more` live objects.
    fn add_live(&self, more: i64) {
        self.left.set(self.left.get() - more);
    }
    #[cfg(any(feature = "hosted", feature = "aot-managed"))]
    fn set_due(&self, due: i64) {
        self.left.set(due - self.live());
        self.due.set(due);
    }
    #[inline]
    pub fn chunk_added(&self) {
        #[cfg(feature = "hosted")]
        self.chunks.fetch_add(1, Relaxed);
        #[cfg(not(feature = "hosted"))]
        self.chunks.set(self.chunks.get() + 1);
    }
    #[cfg(not(feature = "hosted"))]
    fn chunk_removed(&self) {
        self.chunks.set(self.chunks.get() - 1);
    }
    #[inline]
    fn chunks(&self) -> usize {
        #[cfg(feature = "hosted")]
        return self.chunks.load(Relaxed);
        #[cfg(not(feature = "hosted"))]
        self.chunks.get()
    }
    pub fn note_chunks(&self, chunks: usize) {
        #[cfg(feature = "hosted")]
        self.chunks.store(chunks, Relaxed);
        #[cfg(not(feature = "hosted"))]
        self.chunks.set(chunks);
    }
    pub fn add_coroutine_nanos(&self, nanos: u64) {
        #[cfg(feature = "hosted")]
        self.coroutine_nanos.fetch_add(nanos, Relaxed);
        #[cfg(not(feature = "hosted"))]
        self.coroutine_nanos
            .set(self.coroutine_nanos.get().wrapping_add(nanos));
    }
}

/// A cheap view of one heap's counters. Hosted builds can share it across threads.
#[derive(Clone)]
pub struct HeapStats(Shared<RealmCounters>);

impl HeapStats {
    pub fn new(counters: Shared<RealmCounters>) -> HeapStats {
        HeapStats(counters)
    }
    /// Live objects right now (may lag one allocation behind on another thread).
    pub fn live_objects(&self) -> i64 {
        self.0.live()
    }
    /// Bytes of address space the object slab holds (whole chunks, used or spare).
    pub fn slab_bytes(&self) -> u64 {
        #[cfg(feature = "hosted")]
        let chunks = self.0.chunks.load(Relaxed);
        #[cfg(not(feature = "hosted"))]
        let chunks = self.0.chunks.get();
        (chunks as u64).saturating_mul(CHUNK_BYTES as u64)
    }
    /// Total time coroutine bodies ran on pooled worker threads for this heap, measured as wall
    /// time between handoffs.
    pub fn coroutine_time(&self) -> core::time::Duration {
        #[cfg(feature = "hosted")]
        let nanos = self.0.coroutine_nanos.load(Relaxed);
        #[cfg(not(feature = "hosted"))]
        let nanos = self.0.coroutine_nanos.get();
        core::time::Duration::from_nanos(nanos)
    }
}

/// Empty chunks retained between collections. The desktop limit is per class,
/// the small profiles share one allowance across the entire heap.
pub const SPARE_CHUNKS: usize = match PROFILE {
    Profile::Standard => 64,
    Profile::Embedded => 1,
    Profile::Minimal => 0,
};

/// Why a fallible heap allocation could not obtain storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlabError {
    /// Adding a whole chunk would exceed the supplied slab budget.
    Limit,
    /// The allocator could not reserve or commit more storage.
    OutOfMemory,
}

/// One heap: the slab its boxes live in and its counters.
///
/// Exclusivity: a heap is touched by one thread at a time (its owner, or a worker during a
/// strict handoff such as JS's coroutine ping-pong), so its bookkeeping is plain cells; the
/// owning state type asserts `Send` / `Sync` for that protocol.
pub struct Heap<T: GcPayload> {
    pub(crate) slab: slab::ObjHeap<T>,
    pub(crate) scratch: Cell<crate::collect::Scratch>,
    #[cfg(feature = "hosted")]
    pub(crate) steps: RefCell<crate::collect::steps::Steps<T>>,
    counters: Shared<RealmCounters>,
    /// The last [`Heap::trim_after_collection`] that kept a single spare chunk.
    #[cfg(feature = "hosted")]
    last_full_trim: Cell<Option<web_time::Instant>>,
}

impl<T: GcPayload> Heap<T> {
    /// # Safety
    /// The heap must not move once it has allocated (chunks point back at it): keep it in an
    /// `Arc`, a `Box` or a static before the first [`Heap::alloc`].
    pub unsafe fn new() -> Heap<T> {
        let counters = Shared::new(RealmCounters::default());
        let slab = slab::ObjHeap::new(
            #[cfg(not(feature = "hosted"))]
            Shared::new(single::Drops::new(counters.clone())),
        );
        Self::from_parts(slab, counters)
    }

    /// Like [`Self::new`], but report a failed allocation for the counters
    /// or deferred drop queue. Available in standalone nightly builds.
    ///
    /// # Safety
    /// The same address stability requirements apply as for [`Self::new`].
    #[cfg(all(not(feature = "hosted"), feature = "gc-fallible-init"))]
    pub unsafe fn try_new() -> Result<Self, SlabError> {
        let counters =
            Shared::try_new(RealmCounters::default()).map_err(|_| SlabError::OutOfMemory)?;
        let drops = Shared::try_new(single::Drops::new(counters.clone()))
            .map_err(|_| SlabError::OutOfMemory)?;
        Ok(Self::from_parts(slab::ObjHeap::new(drops), counters))
    }

    fn from_parts(slab: slab::ObjHeap<T>, counters: Shared<RealmCounters>) -> Self {
        Heap {
            slab,
            scratch: Cell::new(crate::collect::Scratch::Clean),
            #[cfg(feature = "hosted")]
            steps: RefCell::new(crate::collect::steps::Steps::new()),
            counters,
            #[cfg(feature = "hosted")]
            last_full_trim: Cell::new(None),
        }
    }

    /// An uninitialized slot of slot class `class`. The caller writes a complete box
    /// ([`GcBox::new`]) before anything can observe it (its nonzero weak count is what marks
    /// the slot in use) and takes its strong count with [`Gc::from_raw`].
    #[inline(always)]
    pub fn alloc(&self, class: usize) -> *mut GcBox<T> {
        self.try_alloc(class, usize::MAX)
            .unwrap_or_else(|_| alloc::alloc::handle_alloc_error(slab::chunk_layout()))
    }

    /// Like [`Heap::alloc`], but only grow if the resulting slab fits in
    /// `max_bytes` (including spare chunks). Existing slots can always be reused.
    /// No collection runs here: a caller may hold borrows. On failure it can
    /// release them, collect at a safe point and retry. This bounds the slab,
    /// not storage owned by payloads such as strings and table buffers.
    #[inline(always)]
    pub fn try_alloc(&self, class: usize, max_bytes: usize) -> Result<*mut GcBox<T>, SlabError> {
        let p = self.slab.try_alloc(&self.counters, class, max_bytes);
        #[cfg(feature = "hosted")]
        if p.is_ok() && self.step_due() {
            self.ask_for_step();
        }
        p
    }

    /// A new object in a bare box (slot class 0).
    #[inline]
    pub fn alloc_box(&self, value: T) -> Gc<T> {
        self.try_alloc_box(value, usize::MAX)
            .unwrap_or_else(|_| alloc::alloc::handle_alloc_error(slab::chunk_layout()))
    }

    /// A bare box subject to the growth ceiling of [`Heap::try_alloc`].
    #[inline]
    pub fn try_alloc_box(&self, value: T, max_bytes: usize) -> Result<Gc<T>, SlabError> {
        let p = self.try_alloc(0, max_bytes)?;
        unsafe {
            p.write(GcBox::new(value));
            Ok(Gc::from_raw(p))
        }
    }

    pub fn counters(&self) -> &Shared<RealmCounters> {
        &self.counters
    }

    #[cfg(feature = "hosted")]
    #[inline(always)]
    pub(crate) fn due(&self) -> i64 {
        self.counters.due.get()
    }

    #[cfg(any(feature = "hosted", feature = "aot-managed"))]
    pub(crate) fn set_due(&self, live: i64) {
        self.counters.set_due(live);
    }

    pub fn stats(&self) -> HeapStats {
        HeapStats(self.counters.clone())
    }

    /// Does this object belong to this heap? Check handles at native store
    /// boundaries before installing a traced edge. Ownership follows [`Self::absorb`].
    #[inline]
    pub fn owns(&self, object: &Gc<T>) -> bool {
        // SAFETY: the handle keeps its chunk alive, including after detachment.
        unsafe { slab::owned_by(Gc::as_ptr(object), &self.counters) }
    }

    #[inline]
    pub fn live_objects(&self) -> i64 {
        self.counters.live()
    }

    /// Visit every box whose payload is alive (strong count above zero). `f` must not allocate
    /// or free heap objects (it may take counted handles).
    #[inline]
    pub fn for_each_live(&self, f: impl FnMut(*mut GcBox<T>)) {
        self.slab.for_each_live(f)
    }

    /// Have dying boxes [wait](GcPayload::wait), or not any more.
    #[cfg(all(feature = "aot-dynamic", not(feature = "hosted")))]
    pub(crate) fn have_wait(&self, on: bool) {
        self.slab.drops().waits.set(on);
    }

    /// [`Heap::for_each_live`] with a borrowed handle. `f` must not release a handle it did not
    /// take.
    #[inline]
    pub fn for_each_live_gc(&self, mut f: impl FnMut(&Gc<T>)) {
        self.slab.for_each_live(|b| {
            // SAFETY: a borrowed view of a live box; never dropped.
            f(&core::mem::ManuallyDrop::new(unsafe { Gc::from_raw(b) }))
        })
    }

    /// Strong handles to every live object. Taking a handle only increments counts, so no
    /// object can disappear mid-walk.
    pub fn snapshot(&self) -> Vec<Gc<T>> {
        let mut live = Vec::with_capacity(self.live_objects().max(0) as usize);
        self.slab.for_each_live(|b| unsafe {
            strong_bump(&*b);
            live.push(Gc::from_raw(b));
        });
        live
    }

    /// Return empty chunks to the system, keeping at most `keep` spares per class, and
    /// rebuild the free lists fullest chunk first.
    pub fn trim(&self, keep: usize) {
        self.slab.trim(self.live_objects(), keep);
        self.counters.note_chunks(self.slab.chunk_count());
    }

    /// The trim after a collection: a collection interval's worth of empty chunks (up to
    /// [`SPARE_CHUNKS`]) is kept for the next interval, since mapping and first-touch faulting
    /// fresh chunks every collection costs more than the sweep of a churning program;
    /// everything but one spare goes back at most once a second.
    pub fn trim_after_collection(&self) {
        #[cfg(feature = "hosted")]
        if PROFILE == Profile::Standard {
            return self.trim_hosted();
        }
        self.trim_spares(SPARE_CHUNKS);
    }

    /// Bound empty chunks across all slot classes together.
    pub(crate) fn trim_spares(&self, keep: usize) {
        self.slab.trim_total(keep);
        self.counters.note_chunks(self.slab.chunk_count());
    }

    #[cfg(feature = "hosted")]
    fn trim_hosted(&self) {
        let now = web_time::Instant::now();
        let full = match self.last_full_trim.get() {
            Some(t) if now.duration_since(t) < core::time::Duration::from_secs(1) => false,
            _ => {
                self.last_full_trim.set(Some(now));
                true
            }
        };
        self.trim(if full { 1 } else { SPARE_CHUNKS });
    }

    /// Return every empty chunk, and the whole pages inside runs of free slots of the others, to
    /// the system. For a quiescent host after a collection. Returns the bytes handed back.
    pub fn release_unused(&self) -> usize {
        let bytes = self.slab.release_unused(self.live_objects());
        self.counters.note_chunks(self.slab.chunk_count());
        bytes
    }

    /// Return empty chunks once objects dying by reference count have left more than `spare` of
    /// them empty for a while (see the slab's purge delay). Cheap enough for safe points.
    /// Returns whether chunks were freed.
    #[inline]
    pub fn trim_if_emptied(&self, spare: usize) -> bool {
        let trimmed = self.slab.trim_if_emptied(self.live_objects(), spare);
        if trimmed {
            self.counters.note_chunks(self.slab.chunk_count());
        }
        trimmed
    }

    /// Whether [`Heap::trim_if_emptied`] has anything to look at.
    pub fn trim_due(&self) -> bool {
        self.slab.trim_due(self.live_objects())
    }

    /// Per slot class: `(chunks, slots in use, slots ever handed out, slot size)`.
    pub fn census(&self) -> [(usize, usize, usize, usize); MAX_CLASSES] {
        self.slab.census()
    }

    /// Bytes of the slots of live objects.
    pub fn live_bytes(&self) -> usize {
        self.slab.bytes_of(self.live_objects())
    }

    pub fn chunk_count(&self) -> usize {
        self.slab.chunk_count()
    }

    /// Bytes of its chunks, without looking at them.
    #[inline]
    pub fn slab_bytes(&self) -> usize {
        self.counters.chunks() * CHUNK_BYTES
    }

    /// Bytes of slot memory currently handed back by page-level release.
    pub fn released_bytes(&self) -> usize {
        self.slab.released_bytes()
    }

    /// Make a pending purge of empty chunks due now (tests).
    pub fn expire_purge_delay(&self) {
        self.slab.expire_purge_delay()
    }

    /// Move every chunk (and the live count) of an exclusively owned heap into this one,
    /// preserving box addresses. No allocator or collector may run on either heap meanwhile;
    /// payload-level fixups (JS remaps shapes) are the caller's.
    pub fn absorb(&self, other: &Heap<T>) {
        // A probe follows positions in one heap. Transferring chunks invalidates
        // both walks, so no partial counts can be reused after a handoff.
        #[cfg(feature = "hosted")]
        {
            self.settle();
            other.settle();
            // Taking over a large heap is no reason to look at all of it at once.
            other.slab.take_young(|_| {});
        }
        crate::collect::reset_probe(self);
        crate::collect::reset_probe(other);
        self.slab.absorb(&other.slab, &self.counters);
        let theirs = other.live_objects();
        self.counters.add_live(theirs);
        other.counters.add_live(-theirs);
        self.counters.note_chunks(self.slab.chunk_count());
        other.counters.note_chunks(0);
    }
}

/// Declares the per-thread binding of a heap state type (a struct owning a [`Heap`] plus
/// whatever per-heap state the language keeps), as a unit struct with associated functions:
///
/// - `with(f)`: run `f` on the current state (created by the initializer on first use). One
///   plain TLS load on the fast path. `try_with(f)`: the same without creating a state (for
///   destructors, which may run after teardown or while the state is moved away).
/// - `take()` / `put(state)`: move the state off this thread and back (Python moves its heap
///   with the GIL).
/// - `swap(state)`: make `state` current and return the previous one (JS coroutine workers enter
///   their driver's heap).
/// - `handle()`: a counted handle to the current state; `alive()`: false during thread-local
///   teardown.
///
/// ```ignore
/// lumen_vm::thread_state! {
///     pub(crate) struct HeapTls: MyState = MyState::new_arc();
/// }
/// ```
#[cfg(feature = "hosted")]
#[macro_export]
macro_rules! thread_state {
    ($(#[$meta:meta])* $vis:vis struct $name:ident: $state:ty = $init:expr;) => {
        $(#[$meta])*
        $vis struct $name;

        const _: () = {
            use ::core::cell::{Cell, RefCell};
            use ::std::sync::Arc;

            /// Owner of the current state; clears `CUR` when the thread's locals are torn down,
            /// so a late drop sees "no state" instead of a freed one.
            struct Owner(RefCell<Option<Arc<$state>>>);

            impl Drop for Owner {
                fn drop(&mut self) {
                    let _ = CUR.try_with(|c| c.set(::core::ptr::null()));
                }
            }

            ::std::thread_local! {
                static OWNER: Owner = const { Owner(RefCell::new(None)) };
                /// `Arc::as_ptr` of `OWNER`'s state, or null before first use / after teardown.
                /// Const-initialized and destructor-free: reading it is a plain TLS load.
                static CUR: Cell<*const $state> = const { Cell::new(::core::ptr::null()) };
            }

            #[cold]
            #[inline(never)]
            fn init() -> *const $state {
                OWNER.with(|o| {
                    let mut s = o.0.borrow_mut();
                    let p = Arc::as_ptr(s.get_or_insert_with(|| $init));
                    CUR.with(|c| c.set(p));
                    p
                })
            }

            #[allow(dead_code)]
            impl $name {
                #[inline(always)]
                $vis fn with<R>(f: impl FnOnce(&$state) -> R) -> R {
                    let mut p = CUR.with(|c| c.get());
                    if p.is_null() {
                        p = init();
                    }
                    // SAFETY: `CUR` always mirrors the `Arc` held by this thread's `OWNER`
                    // (updated by `put` / `swap` / `take`, cleared by the owner's destructor),
                    // which keeps the state alive.
                    f(unsafe { &*p })
                }

                /// `f` on the current state, or `None` (creating nothing) when this thread has
                /// none: never bound, moved away by `take`, or torn down.
                #[inline(always)]
                $vis fn try_with<R>(f: impl FnOnce(&$state) -> R) -> Option<R> {
                    let p = CUR.with(|c| c.get());
                    // SAFETY: as in `with`.
                    (!p.is_null()).then(|| f(unsafe { &*p }))
                }

                $vis fn alive() -> bool {
                    CUR.try_with(|_| ()).is_ok() && OWNER.try_with(|_| ()).is_ok()
                }

                $vis fn handle() -> Arc<$state> {
                    init();
                    OWNER.with(|o| o.0.borrow().clone().expect("thread heap state"))
                }

                $vis fn swap(state: Arc<$state>) -> Arc<$state> {
                    let prev = Self::put(state);
                    prev.unwrap_or_else(|| $init)
                }

                $vis fn put(state: Arc<$state>) -> Option<Arc<$state>> {
                    OWNER.with(|o| {
                        let p = Arc::as_ptr(&state);
                        let prev = o.0.borrow_mut().replace(state);
                        CUR.with(|c| c.set(p));
                        prev
                    })
                }

                $vis fn take() -> Option<Arc<$state>> {
                    OWNER.with(|o| {
                        CUR.with(|c| c.set(::core::ptr::null()));
                        o.0.borrow_mut().take()
                    })
                }
            }
        };
    };
}

#[cfg(test)]
pub(crate) mod tests;
