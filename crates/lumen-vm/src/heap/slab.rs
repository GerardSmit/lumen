//! The object slab: every [`GcBox`] lives in a size-aligned chunk owned by one
//! [`Heap`](super::Heap). The collector enumerates objects by walking chunks, allocation pops a
//! free list or bumps a chunk, and freeing a box needs no thread-local lookup because the chunk
//! is found by masking the pointer.
//!
//! A payload declares several slot classes ([`GcPayload::SLOT_SIZES`]): the bare box, and boxes
//! followed by an inline tail the payload manages itself (JS keeps a small object's properties
//! and a small array's elements there, so `{x, y}` or `[a, b]` is one block). Each chunk holds
//! one class; its header records the slot size.
//!
//! A free slot is marked by a zero weak count (a live box always holds at least the implicit
//! weak reference of its strong owners). The free slots of one class form ONE list across all
//! its chunks, threaded through their second words and headed in the heap itself, so the
//! allocation fast path is a single pop (no chunk lookup, no `RefCell` flag) and the slot just
//! freed — still in cache — is the next one handed out; a chunk bump-allocates only slots it
//! never handed out. A free pushes onto that list through its chunk header's pointer to it.
//! Chunks that become empty are returned to the system by [`ObjHeap::trim`], which the
//! collector calls after a sweep and which rebuilds the lists fullest-chunk-first, so sparse
//! chunks drain. Objects that die by reference count never reach a sweep, so
//! [`ObjHeap::trim_if_emptied`] (polled at the interpreter's safe points) trims once enough chunks
//! have emptied and stayed so. Neither taking a slot nor freeing one says how full its chunk is: the
//! slots tell, when somebody asks. (Small heaps keep a count per chunk, to give each back at once.)
//!
//! New boxes are found by [`Marks`], a byte for each [`LINE`] of memory in one table of the heap, and
//! by a bit in the box. Chunks start at multiples of their size, so their headers share few places of
//! the processor's caches: that is why taking a slot leaves them alone.
//!
//! Exclusivity follows the heap: it is touched by one thread at a time, so chunk headers are
//! plain fields.

#[cfg(not(feature = "hosted"))]
use super::single::Drops;
#[cfg(feature = "hosted")]
use super::Teardown;
use super::{GcBox, GcPayload, LiveCount, Profile, RealmCounters, SlabError, PROFILE};
#[cfg(feature = "hosted")]
use super::SPARE_CHUNKS;
use alloc::alloc::Layout;
#[cfg(feature = "hosted")]
use alloc::boxed::Box;
#[cfg(not(feature = "hosted"))]
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::ptr::NonNull;

/// Chunk size and alignment: a box's chunk header is at `ptr & !(CHUNK_BYTES - 1)`.
pub const CHUNK_BYTES: usize = match PROFILE {
    Profile::Standard => 256 << 10,
    Profile::Embedded => 32 << 10,
    Profile::Minimal => 8 << 10,
};
/// A chunk's header.
const HEADER: usize = 64;
/// A bit for each 16 bytes of a chunk, after its header: boxes that are [young](is_young) start in them.
const YOUNG_BYTES: usize = if cfg!(feature = "hosted") { CHUNK_BYTES / 128 } else { 0 };
/// Bytes of a chunk that a cache line of those bits covers.
#[cfg(feature = "hosted")]
const YOUNG_LINE: usize = 64 * 128;
/// Bytes of a chunk for which one of the [`Marks`] stands.
#[cfg(feature = "hosted")]
const LINE: usize = 1 << LINE_SHIFT;
#[cfg(feature = "hosted")]
const LINE_SHIFT: u32 = 10;
/// Whether each chunk counts its slots in use. Without that, [`count`] does when it is asked.
const COUNTS: bool = !cfg!(feature = "hosted") || !matches!(PROFILE, Profile::Standard);
/// Slots start at a cache-line boundary after the header and what follows it.
pub const SLOTS_OFF: usize = HEADER + YOUNG_BYTES;
/// The most slot classes a payload may declare.
pub const MAX_CLASSES: usize = 16;
/// How long empty chunks must stay unused before [`ObjHeap::trim_if_emptied`] returns them.
#[cfg(feature = "hosted")]
const PURGE_DELAY: core::time::Duration = core::time::Duration::from_secs(1);

#[repr(C)]
struct ChunkHdr<T> {
    /// The free list this chunk's slots return to: its class's [`ClassHeap::free`] in the
    /// owning heap (which must not move). A standalone chunk detached from
    /// its heap has none and is returned on its last slot release.
    free: *const FreeList<T>,
    /// The owning heap's [`RealmCounters::left`]: a dying object increments it through its chunk,
    /// with no thread-local lookup. The standalone drop queue keeps it alive.
    left: *const LiveCount,
    /// The owning heap's [`ObjHeap::emptied`] counter. Repointed like `free`.
    emptied: *const Cell<u32>,
    /// What dies with others of the owning heap. Repointed like `free`.
    #[cfg(feature = "hosted")]
    teardown: *const Teardown<T>,
    /// Slots holding a box (live or weak-only): now if chunks [count](COUNTS) them, else when
    /// [`count`] last did.
    used: u32,
    /// The cache lines of the bits for young boxes that have any set.
    #[cfg(feature = "hosted")]
    young: u32,
    /// Slots `[0, bump)` have been handed out or listed as free at least once (the rest were never touched).
    bump: u32,
    /// Bytes per slot and the slot count that fits the chunk.
    slot_size: u32,
    slots: u32,
    /// Bytes of the chunk backed by committed memory, from its start (see [`chunk_alloc`]).
    committed: u32,
    /// Bit `g` set: the pages of granule `g` (see [`granule`]) were handed back to the system.
    /// Every slot overlapping a set granule is free, kept off the free list and never read
    /// until `relist_released` clears the bit. Granule 0 holds this header and is
    /// never released.
    released: u64,
    #[cfg(not(feature = "hosted"))]
    drops: Rc<Drops<T>>,
}

/// Compile-time checks of a payload's slot classes.
const fn check_classes<T: GcPayload>() {
    assert!(CHUNK_BYTES.is_power_of_two());
    let sizes = T::SLOT_SIZES;
    assert!(!sizes.is_empty() && sizes.len() <= MAX_CLASSES);
    assert!(T::SLOT_ALIGN.is_power_of_two());
    assert!(T::SLOT_ALIGN >= core::mem::align_of::<GcBox<T>>());
    assert!(SLOTS_OFF.is_multiple_of(T::SLOT_ALIGN));
    assert!(core::mem::size_of::<ChunkHdr<T>>() <= HEADER);
    #[cfg(feature = "hosted")]
    assert!(CHUNK_BYTES.div_ceil(YOUNG_LINE) <= 32);
    // The free list's link must sit past the header (see `FREE_LINK_OFF`).
    assert!(
        GcBox::<T>::VALUE_OFFSET + core::mem::size_of::<usize>()
            <= core::mem::size_of::<GcBox<T>>()
    );
    let mut k = 0;
    while k < sizes.len() {
        assert!(sizes[k] >= core::mem::size_of::<GcBox<T>>());
        assert!(sizes[k] % T::SLOT_ALIGN == 0);
        assert!(sizes[k] <= CHUNK_BYTES - SLOTS_OFF);
        k += 1;
    }
}

pub(super) fn chunk_layout() -> Layout {
    Layout::from_size_align(CHUNK_BYTES, CHUNK_BYTES).expect("chunk layout")
}

/// Granule in which a chunk's memory is committed as bump allocation reaches it (Windows).
#[cfg(all(windows, feature = "hosted"))]
const COMMIT_STEP: usize = if CHUNK_BYTES < 64 << 10 {
    CHUNK_BYTES
} else {
    64 << 10
};

#[cfg(all(windows, feature = "hosted"))]
mod os {
    use std::ffi::c_void;
    pub const MEM_COMMIT: u32 = 0x1000;
    pub const MEM_RESERVE: u32 = 0x2000;
    pub const MEM_RELEASE: u32 = 0x8000;
    pub const PAGE_READWRITE: u32 = 0x04;
    #[link(name = "kernel32")]
    extern "system" {
        pub fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32)
            -> *mut c_void;
        pub fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    }
}

/// A fresh chunk: `CHUNK_BYTES` of address space aligned to `CHUNK_BYTES`, and how many bytes
/// of it (from the start) are committed.
///
/// On Windows the system allocator serves an over-aligned request by allocating size + align
/// from the heap and committing all of it — a 256 KiB chunk cost 512 KiB of private commit.
/// Instead the chunk is reserved directly (an aligned reservation found by reserving twice the
/// size, releasing it and re-reserving the aligned sub-range) and committed in `COMMIT_STEP`
/// granules as bump allocation reaches them, so a class that holds a handful of objects
/// commits 64 KiB, not 512. Elsewhere untouched pages cost no memory and the system allocator
/// is used.
fn chunk_alloc() -> Result<(NonNull<u8>, usize), SlabError> {
    #[cfg(all(windows, feature = "hosted"))]
    unsafe {
        use os::*;
        for _ in 0..8 {
            // Small chunks already fit Windows' allocation granularity. Keep
            // an aligned reservation instead of racing other allocating threads
            // by freeing it and trying to reserve the very same address.
            let small = CHUNK_BYTES <= 64 << 10;
            let probe = VirtualAlloc(
                core::ptr::null_mut(),
                if small { CHUNK_BYTES } else { 2 * CHUNK_BYTES },
                MEM_RESERVE,
                PAGE_READWRITE,
            );
            if probe.is_null() {
                break;
            }
            let aligned = (probe as usize + CHUNK_BYTES - 1) & !(CHUNK_BYTES - 1);
            let p = if small && aligned == probe as usize {
                probe
            } else {
                VirtualFree(probe, 0, MEM_RELEASE);
                // Another thread may take the range between the release and this reserve: retry.
                VirtualAlloc(aligned as *mut _, CHUNK_BYTES, MEM_RESERVE, PAGE_READWRITE)
            };
            if p.is_null() {
                continue;
            }
            if VirtualAlloc(p, COMMIT_STEP, MEM_COMMIT, PAGE_READWRITE).is_null() {
                VirtualFree(p, 0, MEM_RELEASE);
                break;
            }
            #[cfg(feature = "mem-stats")]
            lumen_common::fastalloc::note_slab(CHUNK_BYTES as isize);
            lumen_common::fastalloc::note_external(CHUNK_BYTES as isize);
            return Ok((NonNull::new_unchecked(p.cast()), COMMIT_STEP));
        }
        Err(SlabError::OutOfMemory)
    }
    #[cfg(not(all(windows, feature = "hosted")))]
    {
        let raw = unsafe { alloc::alloc::alloc(chunk_layout()) };
        Ok((
            NonNull::new(raw).ok_or(SlabError::OutOfMemory)?,
            CHUNK_BYTES,
        ))
    }
}

/// Commit the chunk's memory up to at least `end` bytes from its start (Windows; see
/// [`chunk_alloc`]).
#[cfg(all(windows, feature = "hosted"))]
#[cold]
#[inline(never)]
fn chunk_commit<T>(
    hdr: &mut ChunkHdr<T>,
    chunk: *mut ChunkHdr<T>,
    end: usize,
) -> Result<(), SlabError> {
    let want = (end.div_ceil(COMMIT_STEP) * COMMIT_STEP).min(CHUNK_BYTES);
    let from = hdr.committed as usize;
    let p = unsafe {
        os::VirtualAlloc(
            chunk.cast::<u8>().add(from).cast(),
            want - from,
            os::MEM_COMMIT,
            os::PAGE_READWRITE,
        )
    };
    if p.is_null() {
        return Err(SlabError::OutOfMemory);
    }
    hdr.committed = want as u32;
    Ok(())
}

/// Release a chunk from [`chunk_alloc`].
unsafe fn chunk_free<T>(c: *mut ChunkHdr<T>) {
    #[cfg(not(feature = "hosted"))]
    core::ptr::drop_in_place(c);
    #[cfg(all(windows, feature = "hosted"))]
    {
        os::VirtualFree(c.cast(), 0, os::MEM_RELEASE);
        #[cfg(feature = "mem-stats")]
        lumen_common::fastalloc::note_slab(-(CHUNK_BYTES as isize));
        lumen_common::fastalloc::note_external(-(CHUNK_BYTES as isize));
    }
    #[cfg(not(all(windows, feature = "hosted")))]
    alloc::alloc::dealloc(c.cast(), chunk_layout());
}

/// # Safety
/// The slot of `p` is taken, and its heap or a sink of its chunk is there.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(super) unsafe fn teardown<'a, T>(p: *const GcBox<T>) -> &'a Teardown<T> {
    &*(*chunk_of(p)).teardown
}

#[inline(always)]
fn chunk_of<T>(p: *const GcBox<T>) -> *mut ChunkHdr<T> {
    p.map_addr(|addr| addr & !(CHUNK_BYTES - 1))
        .cast_mut()
        .cast()
}

/// Where a heap lists the free slots like that of one box, for code that takes one as
/// [`ObjHeap::try_alloc`] does.
pub struct SlotSource {
    /// The address of the first one's address, zero when there is none.
    pub free: usize,
    /// Where a free slot has the address of the next one, and of one that is taken later, if it has.
    pub link: i32,
    pub later: Option<i32>,
    /// The bytes of a slot.
    pub size: u32,
    /// The address of a word that counts down with each new box. The heap wants to be asked for the
    /// one that would leave nothing.
    pub left: usize,
    /// Where the marks of new boxes are: the address of the first one's address, and that of the bits
    /// that are left of the number of one. Such a number is an address without its last `line` bits.
    #[cfg(feature = "hosted")]
    pub marks: (usize, usize),
    #[cfg(feature = "hosted")]
    pub line: u32,
    /// If chunks count their slots in use: the bits of an address that name the chunk, and where in it that
    /// count of 32 bits is.
    pub used: Option<(i64, i32)>,
}

/// # Safety
/// The handle pins the slot and its chunk, which a heap owns.
pub(super) unsafe fn source_of<T>(p: *const GcBox<T>) -> SlotSource {
    let chunk = &*chunk_of(p);
    SlotSource {
        free: chunk.free as usize,
        link: GcBox::<T>::VALUE_OFFSET as i32,
        later: FreeList::<T>::LATER.then_some((GcBox::<T>::VALUE_OFFSET + size_of::<*mut GcBox<T>>()) as i32),
        size: chunk.slot_size,
        left: chunk.left as usize,
        #[cfg(feature = "hosted")]
        marks: {
            let counters = chunk.left as usize - RealmCounters::LEFT;
            (counters + RealmCounters::MARKS, counters + RealmCounters::MARK_BITS)
        },
        #[cfg(feature = "hosted")]
        line: LINE_SHIFT,
        used: COUNTS.then_some((!(CHUNK_BYTES as i64 - 1), core::mem::offset_of!(ChunkHdr<T>, used) as i32)),
    }
}

/// # Safety
/// The handle pins the slot and its chunk for the whole comparison.
pub(super) unsafe fn owned_by<T>(p: *const GcBox<T>, counters: &RealmCounters) -> bool {
    core::ptr::eq((*chunk_of(p)).left, &counters.left)
}

/// # Safety
/// The slot is still held by its implicit weak reference.
#[cfg(not(feature = "hosted"))]
pub(super) unsafe fn drops<T>(p: *const GcBox<T>) -> Rc<Drops<T>> {
    (*chunk_of(p)).drops.clone()
}

#[inline(always)]
fn slot<T>(chunk: NonNull<ChunkHdr<T>>, i: usize) -> *mut GcBox<T> {
    unsafe {
        let size = (*chunk.as_ptr()).slot_size as usize;
        chunk
            .as_ptr()
            .cast::<u8>()
            .add(SLOTS_OFF + i * size)
            .cast::<GcBox<T>>()
    }
}

/// Have the memory at `p`, which may be no address at all, in the cache soon.
#[inline(always)]
pub(super) fn prefetch<T>(p: *const T) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: every such processor has the instruction, which never faults.
    unsafe {
        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(p.cast());
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = p;
}

/// [`prefetch`] of the box at `p`, which may be of two lines or more.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(super) fn prefetch_box<T>(p: *const GcBox<T>) {
    prefetch(p);
    let size = size_of::<GcBox<T>>();
    if size > 64 {
        prefetch(p.cast::<u8>().wrapping_add(64));
        // Its slot may go on behind it.
        prefetch(p.cast::<u8>().wrapping_add(size + 32));
    }
}

/// The free list's link lives in a dead box's first word after the 8-byte header, whose zero
/// weak count (bytes 4..6) marks the slot free. A pointer-sized step from the box start is the
/// same place on 64-bit targets, but on 32-bit it lands on the header itself: the link
/// overwrote the weak count, free slots read as live, their pages were never released and a
/// free-list rebuild dropped them for good. A compact payload can also have
/// four-byte alignment and a 20-byte stride on a host with 8-byte pointers.
#[inline(always)]
unsafe fn free_next<T>(p: *mut GcBox<T>) -> *mut GcBox<T> {
    p.cast::<u8>()
        .add(GcBox::<T>::VALUE_OFFSET)
        .cast::<*mut GcBox<T>>()
        .read_unaligned()
}

#[inline(always)]
unsafe fn set_free_next<T>(p: *mut GcBox<T>, next: *mut GcBox<T>) {
    p.cast::<u8>()
        .add(GcBox::<T>::VALUE_OFFSET)
        .cast::<*mut GcBox<T>>()
        .write_unaligned(next)
}

/// The free slots of a class, threaded through their boxes: each has the address of the one listed before
/// it, which is taken after it, and that of one that is taken [`FreeList::AHEAD`] later. By the time the
/// program comes to that, it has been fetched: free slots lie anywhere. The second address is a hint alone,
/// and may be of no slot any more.
#[repr(C)]
struct FreeList<T> {
    head: Cell<*mut GcBox<T>>,
    /// The heads there were before the last slots were listed, from the oldest at `at` on.
    #[cfg(feature = "hosted")]
    heads: [Cell<*mut GcBox<T>>; 8],
    #[cfg(feature = "hosted")]
    at: Cell<usize>,
}

impl<T> FreeList<T> {
    #[cfg(feature = "hosted")]
    const AHEAD: usize = 8;
    /// Whether a slot has room for both addresses.
    const LATER: bool = cfg!(feature = "hosted") && size_of::<GcBox<T>>() >= GcBox::<T>::VALUE_OFFSET + 2 * size_of::<*mut GcBox<T>>();

    const fn new() -> FreeList<T> {
        FreeList {
            head: Cell::new(core::ptr::null_mut()),
            #[cfg(feature = "hosted")]
            heads: [const { Cell::new(core::ptr::null_mut()) }; Self::AHEAD],
            #[cfg(feature = "hosted")]
            at: Cell::new(0),
        }
    }

    /// List the free slot `p`, whose weak count says that it is one.
    #[inline(always)]
    unsafe fn push(&self, p: *mut GcBox<T>) {
        let head = self.head.replace(p);
        set_free_next(p, head);
        #[cfg(feature = "hosted")]
        if Self::LATER {
            let at = self.at.get() % Self::AHEAD;
            self.at.set(at + 1);
            free_later(p).write_unaligned(self.heads[at].replace(head));
        }
    }

    #[inline(always)]
    fn take(&self) -> Option<*mut GcBox<T>> {
        let p = self.head.get();
        if p.is_null() {
            return None;
        }
        // SAFETY: a listed slot.
        unsafe {
            self.head.set(free_next(p));
            #[cfg(feature = "hosted")]
            if Self::LATER {
                let later = free_later(p).read_unaligned();
                prefetch_box(later);
            }
        }
        Some(p)
    }
}

#[cfg(feature = "hosted")]
#[inline(always)]
fn free_later<T>(p: *mut GcBox<T>) -> *mut *mut GcBox<T> {
    p.cast::<u8>().wrapping_add(GcBox::<T>::VALUE_OFFSET).cast::<*mut GcBox<T>>().wrapping_add(1)
}

#[inline]
fn is_free<T>(b: *const GcBox<T>) -> bool {
    unsafe { (*b).weak.get() == 0 }
}

/// The slots of a chunk that were handed out at least once and whose pages are there, by their number.
#[inline]
fn slots_there<T>(c: NonNull<ChunkHdr<T>>, range: core::ops::Range<usize>) -> impl DoubleEndedIterator<Item = *mut GcBox<T>> {
    // SAFETY: a chunk of a heap. Nothing hands out slots or pages during the walk.
    let hdr = unsafe { c.as_ref() };
    let (released, size) = (hdr.released, hdr.slot_size as usize);
    let gs = if released != 0 { granule() } else { 0 };
    (range.start..range.end.min(hdr.bump as usize))
        .filter(move |&i| gs == 0 || slot_granule_mask(i, size, gs) & released == 0)
        .map(move |i| slot(c, i))
}

/// Have the header of `c` say how many of its slots are in use.
fn count<T>(c: NonNull<ChunkHdr<T>>) -> u32 {
    if !COUNTS {
        let used = slots_there(c, 0..usize::MAX).filter(|&b| !is_free(b)).count() as u32;
        // SAFETY: a chunk of a heap, which nothing else looks at meanwhile.
        unsafe { (*c.as_ptr()).used = used };
    }
    // SAFETY: as above.
    unsafe { c.as_ref().used }
}

fn is_empty<T>(c: NonNull<ChunkHdr<T>>) -> bool {
    if COUNTS {
        // SAFETY: a chunk of a heap.
        return unsafe { c.as_ref().used } == 0;
    }
    slots_there(c, 0..usize::MAX).all(|b| is_free(b))
}

/// A byte for each [`LINE`] of the memory of a heap, set when a new box starts there. Lines share one when
/// their addresses differ by a multiple of what the table covers. That is more than the heap has, but its
/// chunks can lie far apart.
#[cfg(feature = "hosted")]
struct Marks(UnsafeCell<Box<[Cell<u8>]>>);

#[cfg(feature = "hosted")]
impl Marks {
    const PER_CHUNK: usize = CHUNK_BYTES / LINE;

    /// Those of the chunk `c`.
    fn of<T>(&self, c: NonNull<ChunkHdr<T>>) -> &[Cell<u8>] {
        // SAFETY: only `reserve` replaces the table, which nobody calls who looks at it.
        let all = unsafe { &*self.0.get() };
        let at = (c.as_ptr().addr() >> LINE_SHIFT) & (all.len() - 1);
        &all[at..at + Self::PER_CHUNK]
    }

    #[inline(always)]
    fn set<T>(&self, p: *mut GcBox<T>) {
        // SAFETY: as in `of`.
        let all = unsafe { &*self.0.get() };
        if let Some(mark) = all.get((p.addr() >> LINE_SHIFT) & all.len().wrapping_sub(1)) {
            mark.set(1);
        }
    }

    /// Have room for `chunks`, the one at `new` and those there are.
    fn reserve<T>(&self, counters: &RealmCounters, chunks: usize, there: impl Iterator<Item = NonNull<ChunkHdr<T>>>) {
        // SAFETY: as in `of`.
        let len = unsafe { &*self.0.get() }.len();
        let want = (chunks * Self::PER_CHUNK * 4).next_power_of_two();
        if want <= len {
            return;
        }
        let more = Marks(UnsafeCell::new((0..want).map(|_| Cell::new(0)).collect()));
        if len != 0 {
            for c in there {
                more.of(c).iter().zip(self.of(c)).for_each(|(to, from)| to.set(to.get() | from.get()));
            }
        }
        // SAFETY: as in `of`.
        let all = unsafe { &mut *self.0.get() };
        *all = more.0.into_inner();
        counters.marks.set(all.as_ptr() as i64);
        counters.mark_bits.set(want as i64 - 1);
    }
}

/// Bytes per releasable granule: the system page size, or zero where pages cannot be handed
/// back (or the chunk would need more than the 64 bits of [`ChunkHdr::released`]).
#[cfg(feature = "hosted")]
pub fn granule() -> usize {
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static GRANULE: AtomicUsize = AtomicUsize::new(usize::MAX);
    let g = GRANULE.load(Relaxed);
    if g != usize::MAX {
        return g;
    }
    let page = lumen_os::rlimit::pagesize() as usize;
    let g = if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )) && page.is_power_of_two()
        && page <= CHUNK_BYTES / 2
        && CHUNK_BYTES / page <= 64
    {
        page
    } else {
        0
    };
    GRANULE.store(g, Relaxed);
    g
}

/// Standalone hosts return complete chunks to their allocator.
#[cfg(not(feature = "hosted"))]
pub const fn granule() -> usize {
    0
}

/// The bits of [`ChunkHdr::released`] covering slot `i` of a chunk with `slot_size`-byte slots.
#[inline]
fn slot_granule_mask(i: usize, slot_size: usize, gs: usize) -> u64 {
    let lo = (SLOTS_OFF + i * slot_size) / gs;
    let hi = (SLOTS_OFF + (i + 1) * slot_size - 1) / gs;
    let width = hi - lo + 1;
    (if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }) << lo
}

/// Hand back the pages of every granule of `c` whose overlapping slots are all free and handed
/// out at least once. Returns the bytes released.
///
/// # Safety
/// `c` must be a chunk of this thread's heap with no outstanding reference into a free slot.
#[cfg(feature = "hosted")]
unsafe fn release_granules<T>(c: NonNull<ChunkHdr<T>>, gs: usize) -> usize {
    let hdr = &mut *c.as_ptr();
    let (size, slots, bump) = (
        hdr.slot_size as usize,
        hdr.slots as usize,
        hdr.bump as usize,
    );
    let mut bytes = 0;
    for g in 1..CHUNK_BYTES / gs {
        if hdr.released >> g & 1 != 0 {
            continue;
        }
        let start = g * gs;
        let lo = (start - SLOTS_OFF) / size;
        if lo >= slots {
            break;
        }
        let hi = ((start + gs - 1 - SLOTS_OFF) / size).min(slots - 1);
        if hi >= bump {
            break;
        }
        let all_free = (lo..=hi)
            .all(|i| slot_granule_mask(i, size, gs) & hdr.released != 0 || is_free(slot(c, i)));
        if all_free && lumen_os::mmap::discard_pages(c.as_ptr().cast::<u8>().add(start), gs) {
            hdr.released |= 1 << g;
            bytes += gs;
        }
    }
    bytes
}

/// One slot class: its free list and chunks.
struct ClassHeap<T> {
    free: FreeList<T>,
    /// The chunk bump allocation draws from once the free list is empty, or null.
    cur: Cell<*mut ChunkHdr<T>>,
    /// Full chunks before this index cannot acquire fresh bump space until a
    /// trim. Rescanning that prefix on every 8 KiB growth would be quadratic.
    next_bump: Cell<usize>,
    #[cfg(feature = "hosted")]
    next_released: Cell<usize>,
    /// Every chunk of this class. Only touched on the slow paths (a chunk switch, the
    /// collector's walk, trimming), never while a caller holds a reference into it.
    chunks: UnsafeCell<Vec<NonNull<ChunkHdr<T>>>>,
}

impl<T> ClassHeap<T> {
    const fn new() -> ClassHeap<T> {
        ClassHeap {
            free: FreeList::new(),
            cur: Cell::new(core::ptr::null_mut()),
            next_bump: Cell::new(0),
            #[cfg(feature = "hosted")]
            next_released: Cell::new(0),
            chunks: UnsafeCell::new(Vec::new()),
        }
    }

    #[allow(clippy::mut_from_ref)]
    fn chunks(&self) -> &mut Vec<NonNull<ChunkHdr<T>>> {
        // SAFETY: see the field docs; the heap is used by one thread at a time.
        unsafe { &mut *self.chunks.get() }
    }

    fn find_bump_space(&self) -> Option<*mut ChunkHdr<T>> {
        let chunks = self.chunks();
        for &c in &chunks[self.next_bump.get()..] {
            self.next_bump.set(self.next_bump.get() + 1);
            let hdr = unsafe { c.as_ref() };
            if hdr.bump < hdr.slots {
                return Some(c.as_ptr());
            }
        }
        None
    }
}

/// The slab. Interior-mutable (plain cells, no `RefCell` flag on the allocation path): a heap
/// is used by one thread at a time (see the module docs), and it must not move once a chunk
/// exists (chunks point at its free-list heads).
pub(crate) struct ObjHeap<T> {
    classes: [ClassHeap<T>; MAX_CLASSES],
    /// Frees that left a chunk empty since the last trim, if chunks [count](COUNTS).
    emptied: Cell<u32>,
    #[cfg(feature = "hosted")]
    marks: Marks,
    /// With fewer live objects than this, enough chunks can be empty to look at them.
    #[cfg(feature = "hosted")]
    sparse: Cell<i64>,
    #[cfg(feature = "hosted")]
    teardown: Teardown<T>,
    #[cfg(feature = "hosted")]
    trims: Cell<u32>,
    /// When a pending purge of empty chunks is due.
    #[cfg(feature = "hosted")]
    purge_at: Cell<Option<web_time::Instant>>,
    #[cfg(not(feature = "hosted"))]
    drops: Rc<Drops<T>>,
}

/// A speculative walk may span several safe points. Keep only indices: a slot
/// can be reused or a whole chunk returned between polls. The chunk allowance
/// makes a pass finite even if every poll also grows the heap.
#[derive(Clone, Copy)]
pub(crate) struct Cursor {
    class: usize,
    chunk: usize,
    slot: usize,
    left: usize,
}

#[cfg(feature = "hosted")]
impl Cursor {
    /// No walk.
    pub(crate) const NONE: Cursor = Cursor { class: usize::MAX, chunk: 0, slot: 0, left: 0 };
    /// A walk that also visits the chunks added meanwhile: for one that is faster than the heap grows.
    pub(crate) const ALL: Cursor = Cursor { class: 0, chunk: 0, slot: 0, left: usize::MAX };

    pub(crate) fn is_none(&self) -> bool {
        self.class == usize::MAX
    }
}

impl<T: GcPayload> ObjHeap<T> {
    /// Move all chunks from an exclusively owned heap, preserving box addresses.
    /// Both heaps must stay pinned, and no allocator or collector may run during
    /// the move. The caller transfers the live count.
    pub(super) fn absorb(&self, other: &Self, counters: &RealmCounters) {
        assert!(!core::ptr::eq(self, other), "cannot absorb the same heap");
        #[cfg(feature = "hosted")]
        {
            self.marks.reserve(counters, self.chunk_count() + other.chunk_count(), self.chunks());
            let theirs: i64 = other.chunks().map(|c| i64::from(unsafe { c.as_ref().slots })).sum();
            self.sparse.set(self.sparse.get() + theirs);
            other.sparse.set(0);
        }
        for (target, source) in self.classes.iter().zip(&other.classes) {
            let mut head = source.free.head.replace(core::ptr::null_mut());
            if !head.is_null() {
                let first = head;
                unsafe {
                    while !free_next(head).is_null() {
                        head = free_next(head);
                    }
                    set_free_next(head, target.free.head.get());
                }
                target.free.head.set(first);
            }
            source.cur.set(core::ptr::null_mut());
            source.next_bump.set(0);
            #[cfg(feature = "hosted")]
            source.next_released.set(0);
            for chunk in source.chunks().drain(..) {
                unsafe {
                    let header = &mut *chunk.as_ptr();
                    header.free = &target.free;
                    header.left = &counters.left;
                    header.emptied = &self.emptied;
                    #[cfg(feature = "hosted")]
                    {
                        header.teardown = &self.teardown;
                    }
                    #[cfg(not(feature = "hosted"))]
                    {
                        header.drops = self.drops.clone();
                    }
                }
                target.chunks().push(chunk);
            }
        }
        self.emptied
            .set(self.emptied.get().saturating_add(other.emptied.replace(0)));
        #[cfg(feature = "hosted")]
        other.purge_at.set(None);
    }

    pub(super) fn new(#[cfg(not(feature = "hosted"))] drops: Rc<Drops<T>>) -> ObjHeap<T> {
        const { check_classes::<T>() };
        ObjHeap {
            // Materialize the initial array as a whole. Some small CPU
            // backends miscompile the indexed loop for repeated copies.
            classes: const { [const { ClassHeap::new() }; MAX_CLASSES] },
            emptied: Cell::new(0),
            #[cfg(feature = "hosted")]
            marks: Marks(UnsafeCell::new(Box::default())),
            #[cfg(feature = "hosted")]
            sparse: Cell::new(0),
            #[cfg(feature = "hosted")]
            teardown: Teardown::new(),
            #[cfg(feature = "hosted")]
            trims: Cell::new(0),
            #[cfg(feature = "hosted")]
            purge_at: Cell::new(None),
            #[cfg(not(feature = "hosted"))]
            drops,
        }
    }

    /// An uninitialized box slot of `class`. The caller writes a complete `GcBox` before
    /// anything can observe it (in particular a nonzero weak count, which is what marks the
    /// slot in use).
    ///
    /// The object is counted here (and no more, through its chunk, after [`note_dead`]).
    #[inline(always)]
    pub(super) fn try_alloc(
        &self,
        counters: &RealmCounters,
        class: usize,
        max_bytes: usize,
    ) -> Result<*mut GcBox<T>, SlabError> {
        debug_assert!(class < T::SLOT_SIZES.len());
        // The mask keeps the class index in range without a bounds check; an out-of-range
        // class still fails in `alloc_slow`, which indexes `SLOT_SIZES`.
        let h = &self.classes[class & (MAX_CLASSES - 1)];
        let p = match h.free.take() {
            Some(p) => {
                if COUNTS {
                    unsafe { (*chunk_of(p)).used += 1 };
                }
                p
            }
            None => self.alloc_slow(counters, class, max_bytes)?,
        };
        // A failed reservation has no slot whose eventual drop could undo this.
        counters.left.set(counters.left.get() - 1);
        #[cfg(feature = "hosted")]
        self.marks.set(p);
        Ok(p)
    }

    /// How many bytes of slots that were never handed out are listed as free at once, in a chunk that has as
    /// many in use: a walk goes over them.
    const LISTED: usize = 4096;

    /// The free list is empty: take a slot of the current chunk that was never handed out and list those
    /// after it, switching to another chunk with untouched slots (or a new one) when it is full.
    #[cold]
    #[inline(never)]
    fn alloc_slow(
        &self,
        counters: &RealmCounters,
        class: usize,
        max_bytes: usize,
    ) -> Result<*mut GcBox<T>, SlabError> {
        let slot_size = T::SLOT_SIZES[class];
        let emptied = &self.emptied;
        let h = &self.classes[class];
        let mut c = h.cur.get();
        if c.is_null() || unsafe { (*c).bump == (*c).slots } {
            c = match h.find_bump_space() {
                Some(c) => c,
                None => {
                    #[cfg(feature = "hosted")]
                    if let Some(p) = self.relist_released(h).then(|| h.free.take()).flatten() {
                        unsafe { (*chunk_of(p)).used += 1 };
                        return Ok(p);
                    }
                    // This class has no room. A spare in a different class must
                    // not cause a false out-of-memory error at the slab ceiling.
                    if max_bytes != usize::MAX && self.chunk_count() >= max_bytes / CHUNK_BYTES {
                        self.trim_total(0);
                        let count = self.chunk_count();
                        counters.note_chunks(count);
                        if count >= max_bytes / CHUNK_BYTES {
                            return Err(SlabError::Limit);
                        }
                    }
                    let chunks = h.chunks();
                    chunks.try_reserve(1).map_err(|_| SlabError::OutOfMemory)?;
                    let (raw, committed) = chunk_alloc()?;
                    let c = raw.cast::<ChunkHdr<T>>();
                    unsafe {
                        c.as_ptr().write(ChunkHdr {
                            free: &h.free,
                            left: &counters.left,
                            emptied,
                            #[cfg(feature = "hosted")]
                            teardown: &self.teardown,
                            used: 0,
                            #[cfg(feature = "hosted")]
                            young: 0,
                            bump: 0,
                            slot_size: slot_size as u32,
                            slots: ((CHUNK_BYTES - SLOTS_OFF) / slot_size) as u32,
                            committed: committed as u32,
                            released: 0,
                            #[cfg(not(feature = "hosted"))]
                            drops: self.drops.clone(),
                        });
                        raw.as_ptr().add(HEADER).write_bytes(0, YOUNG_BYTES);
                    };
                    #[cfg(feature = "hosted")]
                    {
                        self.marks.reserve(counters, self.chunk_count() + 1, self.chunks());
                        let slots = (CHUNK_BYTES - SLOTS_OFF) as i64 / slot_size as i64;
                        let first = if self.chunk_count() == 0 { SPARE_CHUNKS as i64 * slots } else { 0 };
                        self.sparse.set(self.sparse.get() + slots - first);
                    }
                    chunks.push(c);
                    h.next_bump.set(chunks.len());
                    #[cfg(feature = "hosted")]
                    h.next_released.set(chunks.len());
                    counters.chunk_added();
                    c.as_ptr()
                }
            };
            h.cur.set(c);
        }
        unsafe {
            let hdr = &mut *c;
            let (size, first) = (hdr.slot_size as usize, hdr.bump as usize);
            #[cfg(all(windows, feature = "hosted"))]
            {
                let end = SLOTS_OFF + (first + 1) * size;
                if end > hdr.committed as usize {
                    chunk_commit(hdr, c, end)?;
                }
            }
            let there = ((hdr.committed as usize - SLOTS_OFF) / size).min(hdr.slots as usize);
            let end = there.min(first + (Self::LISTED / size).clamp(1, first.max(1)));
            let c = NonNull::new_unchecked(c);
            for p in (first + 1..end).rev().map(|i| slot(c, i)) {
                core::ptr::addr_of_mut!((*p).weak).write(Cell::new(0));
                h.free.push(p);
            }
            hdr.bump = end as u32;
            hdr.used += 1;
            Ok(slot(c, first))
        }
    }
}

impl<T> ObjHeap<T> {
    fn chunks(&self) -> impl Iterator<Item = NonNull<ChunkHdr<T>>> + '_ {
        self.classes.iter().flat_map(|h| h.chunks().iter().copied())
    }

    pub(crate) fn cursor(&self) -> Cursor {
        Cursor {
            class: 0,
            chunk: 0,
            slot: 0,
            left: self.chunk_count(),
        }
    }

    /// Visit at most `budget` positions in one chunk and report the work
    /// consumed. A zero return ends the walk. Visit a resumable slot again
    /// while the callback requests it. No pointers survive a poll.
    ///
    /// The second trace pass walks in reverse. The cursor always measures
    /// offsets from the chosen end, even after a trim, a growth or a reuse.
    /// A stale offset can miss work, so only final verification is exact.
    pub(crate) fn visit_slice(
        &self,
        pos: &mut Cursor,
        reverse: bool,
        budget: usize,
        mut visit: impl FnMut(Option<*mut GcBox<T>>) -> bool,
    ) -> usize {
        while pos.left > 0 && pos.class < MAX_CLASSES {
            let class = if reverse {
                MAX_CLASSES - 1 - pos.class
            } else {
                pos.class
            };
            let chunks = self.classes[class].chunks();
            if pos.chunk >= chunks.len() {
                pos.class += 1;
                pos.chunk = 0;
                pos.slot = 0;
                continue;
            }
            let c = chunks[if reverse {
                chunks.len() - 1 - pos.chunk
            } else {
                pos.chunk
            }];
            // SAFETY: this chunk belongs to the heap and tracing cannot
            // mutate the graph or run the mutator. Recheck on the next poll.
            let hdr = unsafe { c.as_ref() };
            let end = if COUNTS && hdr.used == 0 { 0 } else { hdr.bump as usize };
            let released = hdr.released;
            let gs = if released != 0 { granule() } else { 0 };
            let mut work = 0;
            while work < budget && pos.slot < end {
                let i = if reverse {
                    end - 1 - pos.slot
                } else {
                    pos.slot
                };
                let absent = released != 0
                    && slot_granule_mask(i, hdr.slot_size as usize, gs) & released != 0;
                let p = slot(c, i);
                let live = !absent && !is_free(p) && unsafe { (*p).strong.get() > 0 };
                if !visit(live.then_some(p)) {
                    pos.slot += 1;
                }
                work += 1;
            }
            if work < budget {
                // Empty chunks also cost a unit. Forget a continuation if
                // the rest of the chunk disappeared between polls.
                pos.chunk += 1;
                pos.slot = 0;
                pos.left -= 1;
                visit(None);
                work += 1;
            }
            return work;
        }
        0
    }

    /// Visit every box whose value is alive (strong count above zero). `f` must not allocate
    /// or free heap objects (it may take counted handles).
    pub(super) fn for_each_live(&self, mut f: impl FnMut(*mut GcBox<T>)) {
        for c in self.chunks() {
            if COUNTS && is_empty(c) {
                continue;
            }
            for b in slots_there(c, 0..usize::MAX) {
                if !is_free(b) && unsafe { (*b).strong.get() } > 0 {
                    f(b);
                }
            }
        }
    }

    /// Visit the live boxes that are new, and are not any more.
    #[cfg(feature = "hosted")]
    pub(crate) fn take_young(&self, mut f: impl FnMut(*mut GcBox<T>))
    where
        T: GcPayload,
    {
        for c in self.chunks() {
            let marks = self.marks.of(c);
            let size = unsafe { c.as_ref().slot_size } as usize;
            // The first slot that starts at an offset in the chunk or after it.
            let from = |at: usize| at.saturating_sub(SLOTS_OFF).div_ceil(size);
            let mut line = 0;
            while line < marks.len() {
                if marks[line].get() == 0 {
                    line += 1;
                    continue;
                }
                let first = line;
                while line < marks.len() && marks[line].get() != 0 {
                    line += 1;
                }
                for b in slots_there(c, from(first * LINE)..from(line * LINE)) {
                    // SAFETY: a slot in use holds a whole box.
                    if !is_free(b) && unsafe { (*b).strong.get() > 0 && (*b).gc_take_new() } {
                        f(b);
                    }
                }
            }
        }
        // Not before all of them are done: chunks may share marks.
        self.chunks().for_each(|c| self.marks.of(c).iter().for_each(|m| m.set(0)));
        #[cfg(debug_assertions)]
        self.for_each_live(|b| debug_assert!(!unsafe { (*b).gc_take_new() }, "a new box without a mark"));
    }

    /// No box is [young](is_young) any more.
    #[cfg(feature = "hosted")]
    pub(crate) fn end_young(&self) {
        for h in &self.classes {
            for &c in h.chunks().iter() {
                // SAFETY: a chunk of this heap, whose bits follow its header.
                unsafe {
                    let mut lines = core::mem::take(&mut (*c.as_ptr()).young);
                    while lines != 0 {
                        c.as_ptr().cast::<u8>().add(HEADER + lines.trailing_zeros() as usize * 64).write_bytes(0, 64);
                        lines &= lines - 1;
                    }
                }
            }
        }
    }

    /// How often chunks were given back or put in another order.
    #[cfg(feature = "hosted")]
    pub(crate) fn trims(&self) -> u32 {
        self.trims.get()
    }

    /// Return empty chunks to the system, keeping `keep` spares per class so a
    /// steady allocate/free cycle does not map and unmap chunks each time, and rebuild each
    /// class's free list: the kept empty chunks start over as untouched bump space, and the
    /// free slots of partly used chunks are listed fullest chunk first, so allocation refills
    /// dense chunks and sparse ones get a chance to drain and be returned.
    pub(super) fn trim(&self, live: i64, keep: usize) {
        self.trim_impl(keep, usize::MAX, false);
        #[cfg(feature = "hosted")]
        self.note_sparse(live);
        #[cfg(not(feature = "hosted"))]
        let _ = live;
    }

    /// The small profiles have one allowance shared by all classes. Never let a
    /// collection of a many-class language retain one empty chunk *per class*.
    pub(super) fn trim_total(&self, keep: usize) {
        if self.empty_chunks() > keep {
            self.trim_impl(keep, keep, false);
        } else {
            self.emptied.set(0);
        }
    }

    /// Return every empty chunk, and the whole pages inside runs of free slots of the others,
    /// to the system. For a quiescent host after a collection. Returns the bytes handed back.
    pub(super) fn release_unused(&self, live: i64) -> usize {
        let bytes = self.trim_impl(0, 0, true);
        #[cfg(feature = "hosted")]
        self.note_sparse(live);
        #[cfg(not(feature = "hosted"))]
        let _ = live;
        bytes
    }

    /// Bytes of slot memory currently handed back by page-level release.
    pub(super) fn released_bytes(&self) -> usize {
        let gs = granule();
        self.classes
            .iter()
            .flat_map(|h| h.chunks().iter())
            .map(|c| unsafe { c.as_ref().released }.count_ones() as usize * gs)
            .sum()
    }

    fn trim_impl(&self, keep: usize, mut remaining: usize, release: bool) -> usize {
        let gs = granule();
        let mut returned = 0;
        self.emptied.set(0);
        #[cfg(feature = "hosted")]
        {
            self.purge_at.set(None);
            self.trims.set(self.trims.get().wrapping_add(1));
        }
        #[cfg(not(feature = "hosted"))]
        let _ = release;
        for h in &self.classes {
            let chunks = h.chunks();
            let mut spare = 0;
            chunks.retain(|&c| {
                if count(c) != 0 {
                    return true;
                }
                let hdr = unsafe { &mut *c.as_ptr() };
                if spare < keep && remaining != 0 {
                    spare += 1;
                    remaining -= 1;
                    hdr.bump = 0;
                    hdr.released = 0;
                    return true;
                }
                let already = hdr.released.count_ones() as usize * gs;
                unsafe { chunk_free(c.as_ptr()) };
                returned += CHUNK_BYTES - already;
                false
            });
            #[cfg(feature = "hosted")]
            if release && gs != 0 {
                for &c in chunks.iter() {
                    if unsafe { c.as_ref().used } != 0 {
                        returned += unsafe { release_granules(c, gs) };
                    }
                }
            }
            // Bump into a partially filled chunk before touching a spare.
            // Keep a run of full chunks followed by a partial tail in that
            // order so a trim needn't scramble the collector's scan. Walk
            // backwards to push the fullest chunk's free slots last.
            // Trimming under pressure must not allocate a sorting buffer.
            chunks.sort_unstable_by_key(|c| core::cmp::Reverse(unsafe { c.as_ref().used }));
            h.free.head.set(core::ptr::null_mut());
            for &c in chunks.iter().rev() {
                let hdr = unsafe { c.as_ref() };
                if hdr.used == 0 {
                    continue;
                }
                for b in slots_there(c, 0..usize::MAX).rev() {
                    if is_free(b) {
                        unsafe { h.free.push(b) };
                    }
                }
            }
            h.next_bump.set(0);
            #[cfg(feature = "hosted")]
            h.next_released.set(0);
            h.cur
                .set(h.find_bump_space().unwrap_or(core::ptr::null_mut()));
        }
        returned
    }

    /// Put the slots of the first chunk with released granules back on `h`'s free list (the list
    /// is empty) so allocation reuses them before mapping a new chunk; touching them faults the
    /// pages back in, so later chunks stay released until this one fills. Returns whether any
    /// slot was listed.
    #[cfg(feature = "hosted")]
    fn relist_released(&self, h: &ClassHeap<T>) -> bool {
        let gs = granule();
        let mut any = false;
        for &c in &h.chunks()[h.next_released.get()..] {
            h.next_released.set(h.next_released.get() + 1);
            let hdr = unsafe { &mut *c.as_ptr() };
            let released = core::mem::take(&mut hdr.released);
            if released == 0 {
                continue;
            }
            for i in (0..hdr.bump as usize).rev() {
                if slot_granule_mask(i, hdr.slot_size as usize, gs) & released == 0 {
                    continue;
                }
                let b = slot(c, i);
                unsafe {
                    (*b).weak.set(0);
                    h.free.push(b);
                }
                any = true;
            }
            if any {
                break;
            }
        }
        any
    }

    /// Return empty chunks beyond `spare` once frees have emptied more than `spare` and they are
    /// still empty `PURGE_DELAY` later, keeping a quarter of `spare` per class. The delay is
    /// the hysteresis: a program that drops a big structure and immediately builds another
    /// refills the same chunks instead of unmapping and faulting them back in. Returns whether
    /// chunks were freed.
    ///
    /// A compare of `live`, the number of live objects, while nothing is pending; while a purge is
    /// pending (only after a burst of frees), a clock read.
    #[inline]
    pub(super) fn trim_if_emptied(&self, live: i64, spare: usize) -> bool {
        #[cfg(feature = "hosted")]
        if PROFILE == Profile::Standard {
            if live >= self.sparse.get() && self.purge_at.get().is_none() {
                return false;
            }
            return self.trim_if_emptied_slow(live, spare);
        }
        let _ = live;
        let keep = match PROFILE {
            Profile::Minimal => 0,
            Profile::Embedded => spare.min(1),
            Profile::Standard => unreachable!(),
        };
        // A spare from the previous trim can already occupy the allowance.
        if self.emptied.get() == 0 {
            return false;
        }
        if self.empty_chunks() > keep {
            self.trim_impl(keep, keep, false);
            return true;
        }
        self.emptied.set(0);
        false
    }

    #[cold]
    #[inline(never)]
    #[cfg(feature = "hosted")]
    fn trim_if_emptied_slow(&self, live: i64, spare: usize) -> bool {
        let now = web_time::Instant::now();
        match self.purge_at.get() {
            Some(at) if now < at => return false,
            Some(_) => {
                self.purge_at.set(None);
                if self.empty_chunks() > spare {
                    self.trim(live, spare / 4);
                    return true;
                }
                self.note_sparse(live);
            }
            None => self.purge_at.set(Some(now + PURGE_DELAY)),
        }
        false
    }

    /// Look at the chunks again once as many objects have died as fit [`SPARE_CHUNKS`] of them.
    #[cfg(feature = "hosted")]
    fn note_sparse(&self, live: i64) {
        let (mut chunks, mut slots) = (0, 0);
        for c in self.chunks() {
            chunks += 1;
            slots += i64::from(unsafe { c.as_ref().slots });
        }
        self.sparse.set(if chunks == 0 { 0 } else { live - SPARE_CHUNKS as i64 * (slots / chunks) });
    }

    fn empty_chunks(&self) -> usize {
        self.chunks().filter(|&c| is_empty(c)).count()
    }

    /// Per slot class: `(chunks, slots in use, slots ever handed out, slot size)`.
    pub(crate) fn census(&self) -> [(usize, usize, usize, usize); MAX_CLASSES] {
        core::array::from_fn(|k| {
            let h = &self.classes[k];
            let (mut used, mut bumped, mut size) = (0, 0, 0);
            for &c in h.chunks().iter() {
                used += count(c) as usize;
                let hdr = unsafe { c.as_ref() };
                bumped += hdr.bump as usize;
                size = hdr.slot_size as usize;
            }
            (h.chunks().len(), used, bumped, size)
        })
    }

    /// Bytes of the slots that `live` boxes take.
    pub(super) fn bytes_of(&self, live: i64) -> usize {
        let mut classes = self.classes.iter().filter_map(|h| h.chunks().first());
        match (classes.next(), classes.next()) {
            (Some(c), None) => live.max(0) as usize * unsafe { c.as_ref().slot_size } as usize,
            _ => self.census().iter().map(|&(_, used, _, size)| used * size).sum(),
        }
    }

    pub(super) fn expire_purge_delay(&self) {
        #[cfg(feature = "hosted")]
        if self.purge_at.get().is_some() {
            self.purge_at.set(Some(web_time::Instant::now()));
        }
    }

    pub(super) fn chunk_count(&self) -> usize {
        self.classes.iter().map(|h| h.chunks().len()).sum()
    }
}

#[cfg(not(feature = "hosted"))]
impl<T> Drop for ObjHeap<T> {
    fn drop(&mut self) {
        for class in &mut self.classes {
            for &chunk in class.chunks.get_mut().iter() {
                // SAFETY: this heap owns the chunk. A nonempty chunk still
                // owns the queue and counters, but must never touch a list
                // or an emptied counter inside this heap after detaching.
                let hdr = unsafe { &mut *chunk.as_ptr() };
                if hdr.used == 0 {
                    self.drops.counters.chunk_removed();
                    unsafe { chunk_free(chunk.as_ptr()) };
                } else {
                    hdr.free = core::ptr::null();
                    hdr.emptied = core::ptr::null();
                }
            }
        }
    }
}

#[cfg(feature = "hosted")]
impl<T> Drop for ObjHeap<T> {
    fn drop(&mut self) {
        // Boxes still in use belong to objects that outlive this heap's thread (process exit,
        // or handles leaked across threads); their chunks are leaked rather than freed under
        // them. Empty chunks go back to the system. A leaked chunk's live-count and free-list
        // pointers would dangle once the owning heap is gone, so they are repointed at leaked
        // sinks (slots freed into the sink list are simply never reused).
        let mut left_sink: Option<&'static LiveCount> = None;
        let mut free_sink: Option<&'static FreeList<u8>> = None;
        let mut emptied_sink: Option<&'static Cell<u32>> = None;
        // (Of bytes, as a static thing is of no other type here. It is the same for all.)
        let mut teardown_sink: Option<&'static Teardown<u8>> = None;
        for h in &self.classes {
            for &c in h.chunks().iter() {
                if is_empty(c) {
                    unsafe { chunk_free(c.as_ptr()) };
                } else {
                    let hdr = unsafe { &mut *c.as_ptr() };
                    keep_leaked_chunk(c.as_ptr() as usize);
                    hdr.left = *left_sink.get_or_insert_with(|| Box::leak(Box::new(LiveCount::new(0))));
                    let sink: *const FreeList<u8> = *free_sink.get_or_insert_with(|| Box::leak(Box::new(FreeList::new())));
                    hdr.free = sink.cast();
                    hdr.emptied =
                        *emptied_sink.get_or_insert_with(|| Box::leak(Box::new(Cell::new(0))));
                    let sink: *const Teardown<u8> = *teardown_sink.get_or_insert_with(|| Box::leak(Box::new(Teardown::new())));
                    hdr.teardown = sink.cast();
                }
            }
        }
    }
}

/// Record a chunk [`ObjHeap::drop`] leaks on purpose. The list is never read: it only keeps the
/// chunk referenced, so leak checkers (LeakSanitizer in the fuzz and ASan jobs) see it and what
/// its boxes own as still reachable instead of reporting the whole graph as leaked.
#[cold]
#[cfg(feature = "hosted")]
fn keep_leaked_chunk(c: usize) {
    static LEAKED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    if let Ok(mut leaked) = LEAKED.lock() {
        leaked.push(c);
    }
}

/// Whether [`note_young`] was told of the box since the last [`ObjHeap::end_young`]. Looks at the chunk
/// alone, not at the box.
///
/// # Safety
/// `p` must be a slot handed out by [`ObjHeap::try_alloc`] whose chunk is still mapped.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(super) unsafe fn is_young<T>(p: *const GcBox<T>) -> bool {
    let at = p.addr() & (CHUNK_BYTES - 1);
    let byte = *chunk_of(p).cast::<u8>().add(HEADER + at / 128);
    byte >> (at / 16 % 8) & 1 != 0
}

/// Have a box be [young](is_young).
///
/// # Safety
/// `p` must be a slot handed out by [`ObjHeap::try_alloc`] whose chunk is still mapped.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(crate) unsafe fn note_young<T>(p: *mut GcBox<T>) {
    let chunk = chunk_of(p);
    let at = p.addr() & (CHUNK_BYTES - 1);
    (*chunk).young |= 1 << (at / YOUNG_LINE);
    let byte = chunk.cast::<u8>().add(HEADER + at / 128);
    *byte |= 1 << (at / 16 % 8);
}

/// Count a box's object as dead (its value is about to be dropped).
///
/// # Safety
/// `p` must be a box allocated by [`ObjHeap::try_alloc`] whose chunk is still mapped.
#[inline(always)]
pub(super) unsafe fn note_dead<T>(p: *mut GcBox<T>) {
    let left = &*(*chunk_of(p)).left;
    left.set(left.get() + 1);
}

/// Return a box's slot to its class's free list. The value must already be dropped and both
/// counts zero.
///
/// # Safety
/// `p` must be a box allocated by [`ObjHeap::try_alloc`] whose chunk is still mapped.
#[inline]
pub(super) unsafe fn free<T>(p: *mut GcBox<T>) {
    // Keep the original allocation pointer. A reborrow of just the header
    // does not cover the rest of the block when freeing a detached chunk.
    let chunk = chunk_of(p);
    let c = &mut *chunk;
    #[cfg(not(feature = "hosted"))]
    if c.free.is_null() {
        // No heap remains to reuse this slot. A weak handle, or the
        // implicit weak count of a queued destructor, still pins its own.
        c.used -= 1;
        if c.used == 0 {
            c.drops.counters.chunk_removed();
            chunk_free(chunk);
        }
        return;
    }
    (*p).weak.set(0);
    (*c.free).push(p);
    if COUNTS {
        c.used -= 1;
        if c.used == 0 {
            let e = &*c.emptied;
            e.set(e.get().saturating_add(1));
        }
    }
}
