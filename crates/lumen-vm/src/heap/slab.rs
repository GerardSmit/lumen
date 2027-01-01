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
//! weak reference of its strong owners). A class takes its slots from one [`BLOCK`] at a time, in the
//! order of their addresses: what a program makes together lies together, and it mostly goes through it
//! together too. A fresh block or a wholly vacant one is handed out by advancing one pointer. Only
//! scattered holes and recent returns are on a [list](FreeList), threaded through their second words.
//! A slot that is freed goes on top of the list and is the next one handed out, still in the cache. When
//! many are, those that were freed first only become bits of their chunks. A block with enough of them is
//! ripe, and when the list is empty and the block in use has nothing left, one of those is next.
//! Chunks that become empty are returned to the system by [`ObjHeap::trim`], which the
//! collector calls after a sweep and after which the fullest of the chunks with room are the first to be
//! filled, so sparse chunks drain. Objects that die by reference count never reach a sweep, so
//! [`ObjHeap::trim_if_emptied`] (polled at the interpreter's safe points) trims once enough chunks
//! have emptied and stayed so.
//!
//! New boxes are found by [`Marks`], a byte for each [`LINE`] of memory in one table of the heap, and
//! by a bit in the box. Chunks start at multiples of their size: headers at their starts would all share
//! the same few places of the processor's caches. So a header lies at one of [`PLACES`], by the address of
//! its chunk, and taking a slot leaves it alone.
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

/// Chunk size and alignment.
pub const CHUNK_BYTES: usize = match PROFILE {
    Profile::Standard => 256 << 10,
    Profile::Embedded => 32 << 10,
    Profile::Minimal => 8 << 10,
};
/// A chunk's header.
const HEADER: usize = 192;
/// The part of a chunk that slots are taken from at a time, those that start in it.
const BLOCK: usize = match PROFILE {
    Profile::Standard => 8 << 10,
    _ => CHUNK_BYTES,
};
const BLOCKS: usize = CHUNK_BYTES / BLOCK;
/// A bit for each 16 bytes of a chunk, after its header: free slots that are not listed start in them.
const VACANT_BYTES: usize = CHUNK_BYTES / 128;
/// Bytes of a chunk for which one of the [`Marks`] stands.
#[cfg(feature = "hosted")]
const LINE: usize = 1 << LINE_SHIFT;
#[cfg(feature = "hosted")]
const LINE_SHIFT: u32 = 10;
/// Whether each chunk counts its slots in use. Without that, [`count`] finds out when it is asked.
const COUNTS: bool = !cfg!(feature = "hosted") || !matches!(PROFILE, Profile::Standard);
/// How many places there are for the header of a chunk, a cache line apart (see [`chunk_of`]).
const PLACES: usize = if cfg!(feature = "hosted") && matches!(PROFILE, Profile::Standard) { 32 } else { 1 };
/// Slots start at a cache-line boundary after the header and what follows it, wherever it is.
pub const SLOTS_OFF: usize = (PLACES - 1) * 64 + HEADER + VACANT_BYTES;
/// A block with one in so many of its slots free is ripe. Small heaps have no room to spare.
const RIPE_SHARE: usize = match PROFILE {
    Profile::Standard => 8,
    _ => usize::MAX,
};
/// The most slot classes a payload may declare.
pub const MAX_CLASSES: usize = 16;
/// How long empty chunks must stay unused before [`ObjHeap::trim_if_emptied`] returns them.
#[cfg(feature = "hosted")]
const PURGE_DELAY: core::time::Duration = core::time::Duration::from_secs(1);

#[repr(C)]
struct ChunkHdr<T> {
    /// The free list of this chunk's class: its [`ClassHeap::free`] in the
    /// owning heap (which must not move). A standalone chunk detached from
    /// its heap has none and is returned on its last slot release.
    free: *const FreeList<T>,
    /// The owning heap's [`RealmCounters::left`]: a dying object increments it through its chunk,
    /// with no thread-local lookup. The standalone drop queue keeps it alive.
    left: *const LiveCount,
    /// The blocks that are ripe, and that with how many free slots one is.
    ripe: u32,
    ripe_at: u16,
    /// The chunk is one of those from [`FreeList::ripe`] on.
    waits: bool,
    next_ripe: *mut ChunkHdr<T>,
    /// The owning heap's [`ObjHeap::emptied`] counter. Repointed like `free`.
    emptied: *const Cell<u32>,
    /// What dies with others of the owning heap. Repointed like `free`.
    #[cfg(feature = "hosted")]
    teardown: *const Teardown<T>,
    /// Slots holding a box (live or weak-only): now if chunks [count](COUNTS) them, else when
    /// [`count`] last did.
    used: u32,
    /// End of the reserved prefix. Only the part up to `initialized` may be read.
    bump: u32,
    /// Bytes per slot and the slot count that fits the chunk.
    slot_size: u32,
    slots: u32,
    /// Bytes of the chunk backed by committed memory, from its start (see [`chunk_alloc`]).
    committed: u32,
    /// Bit `g` set: the pages of granule `g` (see [`granule`]) were handed back to the system.
    /// Every slot overlapping a set granule is free, has no bit and is never read
    /// until `relist_released` clears the bit. Those that hold this header or what
    /// follows it are never released.
    released: u64,
    /// The number of such slots.
    away: u32,
    /// The bits for free slots that are set, by block.
    vacant: [u16; BLOCKS],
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
            start_of(chunk).add(from).cast(),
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
        os::VirtualFree(start_of(c).cast(), 0, os::MEM_RELEASE);
        #[cfg(feature = "mem-stats")]
        lumen_common::fastalloc::note_slab(-(CHUNK_BYTES as isize));
        lumen_common::fastalloc::note_external(-(CHUNK_BYTES as isize));
    }
    #[cfg(not(all(windows, feature = "hosted")))]
    alloc::alloc::dealloc(start_of(c), chunk_layout());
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
    header_in(p.cast_mut().cast())
}

/// The header of the chunk that `p` is in.
#[inline(always)]
fn header_in<T>(p: *mut u8) -> *mut ChunkHdr<T> {
    p.map_addr(|addr| (addr & !(CHUNK_BYTES - 1)) + addr / CHUNK_BYTES % PLACES * 64).cast()
}

/// Where the chunk of a header starts.
#[inline(always)]
fn start_of<T>(c: *mut ChunkHdr<T>) -> *mut u8 {
    c.cast::<u8>().map_addr(|addr| addr & !(CHUNK_BYTES - 1))
}

/// Where a heap lists the free slots like that of one box, for code that takes one as
/// [`ObjHeap::try_alloc`] does.
pub struct SlotSource {
    /// The address of the first one's address, zero when there is none.
    pub free: usize,
    /// Where a free slot has the address of the next one.
    pub link: i32,
    /// The bytes of a slot.
    pub size: u32,
    /// The address of a word that counts down with each new box. The heap wants to be asked for the
    /// one that would leave nothing.
    pub left: usize,
    /// The address of the count that this one counts down from: the difference is how many boxes are alive.
    pub due: usize,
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

/// Where the slot of a dead box goes, for code that does what [`note_dead`] and [`free`] do. The heap has to be asked
/// when a chunk has no slot in use after that, or `most` slots came to the list.
#[cfg(not(feature = "hosted"))]
pub struct SlotReturn {
    /// The bits of an address that name the chunk.
    pub chunk: i64,
    /// Offsets in the chunk: of the address of its free list, which begins with the first slot, of the address of the
    /// count [`SlotSource::left`], and of the count of slots in use, of 32 bits.
    pub free: usize,
    pub left: usize,
    pub used: usize,
    /// The offset in the free list of how many slots came to it.
    pub pushed: usize,
    pub most: usize,
}

#[cfg(not(feature = "hosted"))]
impl SlotReturn {
    pub const fn of<T>() -> Self {
        use core::mem::offset_of;
        assert!(COUNTS && PLACES == 1 && offset_of!(FreeList<T>, head) == 0);
        Self {
            chunk: !(CHUNK_BYTES as i64 - 1), free: offset_of!(ChunkHdr<T>, free), left: offset_of!(ChunkHdr<T>, left),
            used: offset_of!(ChunkHdr<T>, used), pushed: offset_of!(FreeList<T>, pushed), most: THIN_AT,
        }
    }
}

/// # Safety
/// The handle pins the slot and its chunk, which a heap owns.
pub(super) unsafe fn source_of<T>(p: *const GcBox<T>) -> SlotSource {
    let chunk = &*chunk_of(p);
    SlotSource {
        free: chunk.free as usize,
        link: GcBox::<T>::VALUE_OFFSET as i32,
        size: chunk.slot_size,
        left: chunk.left as usize,
        due: chunk.left as usize - RealmCounters::LEFT + RealmCounters::DUE,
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

/// The queue that [`drops`] gives, without a count of its own.
///
/// # Safety
/// The slot is still held by its implicit weak reference, and stays so for `'a`.
#[cfg(not(feature = "hosted"))]
pub(super) unsafe fn queue<'a, T>(p: *const GcBox<T>) -> &'a Drops<T> {
    &(*chunk_of(p)).drops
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
        start_of(chunk.as_ptr()).add(SLOTS_OFF + i * size).cast::<GcBox<T>>()
    }
}

/// Have the memory at `p`, which may be no address at all, in the cache soon. Not on ARM64: with it, collections on an
/// Apple M1 took as long or a little longer.
#[cfg(feature = "hosted")]
#[inline(always)]
pub(crate) fn prefetch<T>(p: *const T) {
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
pub(crate) fn prefetch_box<T>(p: *const GcBox<T>) {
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

/// The returned slots take priority over the run in [next, end). Native code can take either
/// without touching a chunk header or reading a single byte of a fresh slot.
#[repr(C)]
struct FreeList<T> {
    head: Cell<*mut GcBox<T>>,
    /// Frees since it was [thinned](FreeList::thin). During a bulk sweep
    /// THIN_AT is added so even native returns defer to the heap.
    pushed: Cell<usize>,
    next: Cell<*mut u8>,
    end: Cell<*mut u8>,
    stride: Cell<usize>,
    /// The run is the uninitialized suffix of this chunk, or null for a swept run.
    fresh: Cell<*mut ChunkHdr<T>>,
    block: Cell<*mut u8>,
    /// The first of the chunks with ripe blocks.
    ripe: Cell<*mut ChunkHdr<T>>,
    /// The blocks that got ripe last, `count` in all, the last of them behind the others. They may have been
    /// taken since.
    recent: [Cell<*mut u8>; RECENT],
    count: Cell<usize>,
}

#[cfg(feature = "jit")]
impl SlotSource {
    /// Word offsets from `free`, scaled to the target pointer width by native code.
    pub(crate) const NEXT: i32 = (core::mem::offset_of!(FreeList<()>, next) / size_of::<usize>()) as i32;
    pub(crate) const END: i32 = (core::mem::offset_of!(FreeList<()>, end) / size_of::<usize>()) as i32;
    pub(crate) const STRIDE: i32 = (core::mem::offset_of!(FreeList<()>, stride) / size_of::<usize>()) as i32;
}

/// How many slots are freed before the list is thinned, and how many of them stay on it.
const THIN_AT: usize = 4096;
const KEPT: usize = 2048;
/// How many blocks a class knows that got ripe last. The others are found through their chunks.
const RECENT: usize = match super::PROFILE {
    super::Profile::Standard => 32,
    super::Profile::Embedded => 4,
    super::Profile::Minimal => 2,
};

#[test]
fn nested_sweeps_restore_the_thinning_count_even_on_unwind() {
    use super::tests::{new_heap, Node};
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let heap = new_heap();
    let pushed = &heap.slab.classes[0].free.pushed;
    let mut held = (0..THIN_AT * 2).map(|i| heap.alloc_box(Node::new(i as u32))).collect::<std::vec::Vec<_>>();
    held.truncate(THIN_AT + 1);
    assert_eq!(pushed.get(), THIN_AT - 1);
    heap.slab.release_batch(KEPT, || {
        drop(held.pop());
        assert_eq!(pushed.get(), THIN_AT * 2 - 1);
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            heap.slab.release_batch(KEPT, || {
                held.truncate(1);
                heap.trim(1);
                assert_eq!(pushed.get(), THIN_AT * 3 - 1);
                panic!("interrupted sweep");
            });
        }));
        assert!(unwound.is_err());
        assert_eq!(pushed.get(), THIN_AT * 2 - 1);
    });
    assert_eq!(pushed.get(), THIN_AT - 1);
    drop(held);
    assert_eq!(pushed.get(), 0);
    assert_eq!(heap.live_objects(), 0);
}

impl<T> FreeList<T> {
    const fn new() -> FreeList<T> {
        FreeList {
            head: Cell::new(core::ptr::null_mut()),
            pushed: Cell::new(0),
            next: Cell::new(core::ptr::null_mut()),
            end: Cell::new(core::ptr::null_mut()),
            stride: Cell::new(0),
            fresh: Cell::new(core::ptr::null_mut()),
            block: Cell::new(core::ptr::null_mut()),
            ripe: Cell::new(core::ptr::null_mut()),
            recent: [const { Cell::new(core::ptr::null_mut()) }; RECENT],
            count: Cell::new(0),
        }
    }

    /// List the free slot `p`, whose weak count says that it is one.
    #[inline(always)]
    unsafe fn push(&self, p: *mut GcBox<T>) {
        set_free_next(p, self.head.replace(p));
    }

    #[inline(always)]
    fn take(&self, listed: impl FnOnce(*mut GcBox<T>)) -> Option<*mut GcBox<T>> {
        let p = self.head.get();
        if !p.is_null() {
            // SAFETY: a listed slot.
            self.head.set(unsafe { free_next(p) });
            listed(p);
            return Some(p);
        }
        let next = self.next.get();
        if next == self.end.get() { return None; }
        self.next.set(next.wrapping_add(self.stride.get()));
        Some(next.cast())
    }

    /// Have only the slots stay on the list that were freed last. The chunks say that the others are free.
    #[cold]
    #[inline(never)]
    fn thin(&self) {
        self.pushed.set(0);
        let mut last = self.head.get();
        // SAFETY: listed slots, of chunks of the heap.
        unsafe {
            for _ in 1..KEPT {
                if last.is_null() {
                    return;
                }
                last = free_next(last);
            }
            if last.is_null() {
                return;
            }
            let mut p = free_next(last);
            set_free_next(last, core::ptr::null_mut());
            while !p.is_null() {
                let next = free_next(p);
                vacate(chunk_of(p), p);
                p = next;
            }
        }
    }
}

/// The byte with the bit for the slot `p`, should it be free, and that bit.
#[inline(always)]
fn vacancy<T>(c: *mut ChunkHdr<T>, p: *mut GcBox<T>) -> (*mut u8, u8) {
    let at = p.addr() & (CHUNK_BYTES - 1);
    (c.cast::<u8>().wrapping_add(HEADER + at / 128), 1 << (at / 16 % 8))
}

/// Have the chunk `c` of the free slot `p`, which is not listed, say so.
///
/// # Safety
/// Both are of a heap, and the chunk does not say so yet.
#[inline(always)]
unsafe fn vacate<T>(c: *mut ChunkHdr<T>, p: *mut GcBox<T>) {
    let (byte, bit) = vacancy(c, p);
    *byte |= bit;
    let block = p.addr() % CHUNK_BYTES / BLOCK;
    let n = (*c).vacant[block] + 1;
    (*c).vacant[block] = n;
    if n == (*c).ripe_at {
        ripen(c, block);
    }
}

/// Have the block `block` of `c` be ripe, unless it is the one that slots are taken from.
///
/// # Safety
/// The chunk is of a heap.
#[cold]
unsafe fn ripen<T>(c: *mut ChunkHdr<T>, block: usize) {
    let list = &*(*c).free;
    let start = start_of(c).add(block * BLOCK);
    if list.block.get() == start {
        return;
    }
    (*c).ripe |= 1 << block;
    list.recent[list.count.get() % RECENT].set(start);
    list.count.set(list.count.get() + 1);
    if !(*c).waits {
        (*c).waits = true;
        (*c).next_ripe = list.ripe.replace(c);
    }
}

#[inline]
fn is_free<T>(b: *const GcBox<T>) -> bool {
    unsafe { (*b).weak.get() == 0 }
}

/// A fresh run reserves slots without writing even their weak counts. A walk can see only
/// the claimed prefix, including claims made by native code since the last refill.
#[inline]
fn initialized<T>(c: NonNull<ChunkHdr<T>>) -> usize {
    // SAFETY: the chunk is attached to this heap until the walk ends.
    let (hdr, list) = unsafe { (c.as_ref(), &*c.as_ref().free) };
    if list.fresh.get() == c.as_ptr() {
        (list.next.get().addr() - slot(c, 0).addr()) / hdr.slot_size as usize
    } else {
        hdr.bump as usize
    }
}

/// The slots of a chunk that were handed out at least once and whose pages are there, by their number.
#[inline]
fn slots_there<T>(c: NonNull<ChunkHdr<T>>, range: core::ops::Range<usize>) -> impl DoubleEndedIterator<Item = *mut GcBox<T>> {
    // SAFETY: a chunk of a heap. Nothing hands out slots or pages during the walk.
    let hdr = unsafe { c.as_ref() };
    let (released, size) = (hdr.released, hdr.slot_size as usize);
    let gs = if released != 0 { granule() } else { 0 };
    (range.start..range.end.min(initialized(c)))
        .filter(move |&i| gs == 0 || slot_granule_mask(i, size, gs) & released == 0)
        .map(move |i| slot(c, i))
}

/// Have the header of `c` say how many of its slots are in use. None of them is listed as free.
fn count<T>(c: NonNull<ChunkHdr<T>>) -> u32 {
    // SAFETY: a chunk of a heap, which nothing else looks at meanwhile.
    let hdr = unsafe { &mut *c.as_ptr() };
    let used = hdr.bump - hdr.away - hdr.vacant.iter().map(|&n| u32::from(n)).sum::<u32>();
    debug_assert!(!COUNTS || used == hdr.used);
    debug_assert_eq!(used as usize, slots_there(c, 0..usize::MAX).filter(|&b| !is_free(b)).count());
    hdr.used = used;
    used
}

/// Keep the fullest chunks first after trimming. The per-program runtime
/// uses an in-place min-heap so the slab need not link a general-purpose
/// partitioning sort. Like the shared profile it needs no scratch storage
/// and is bounded by O(n log n) even under memory pressure.
#[cfg(feature = "aot-specialize")]
fn fullest_first<T: Copy>(chunks: &mut [T], used: impl Fn(T) -> u32) {
    let mut end = chunks.len();
    let mut root = end / 2;
    while end > 1 {
        if root > 0 {
            // Build the heap from its last parent up to its root.
            root -= 1;
        } else {
            // Move the least occupied chunk to the end of the unsorted prefix.
            end -= 1;
            chunks.swap(0, end);
        }
        let mut i = root;
        while i < end / 2 {
            let mut child = 2 * i + 1;
            if child + 1 < end && used(chunks[child + 1]) < used(chunks[child]) { child += 1; }
            if used(chunks[i]) <= used(chunks[child]) { break; }
            chunks.swap(i, child);
            i = child;
        }
    }
}

#[cfg(all(test, feature = "aot-specialize"))]
#[test]
fn trim_orders_chunks_by_occupancy_and_preserves_every_chunk() {
    for n in 0..=96 {
        let mut chunks: Vec<u32> = (0..n).collect();
        let occupancy = |id: u32| id * 17 % 13;
        fullest_first(&mut chunks, occupancy);
        assert!(chunks.windows(2).all(|p| occupancy(p[0]) >= occupancy(p[1])));
        chunks.sort_unstable();
        assert!(chunks.into_iter().eq(0..n));
    }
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
        let at = (start_of(c.as_ptr()).addr() >> LINE_SHIFT) & (all.len() - 1);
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

    #[cfg(debug_assertions)]
    fn has<T>(&self, p: *mut GcBox<T>) -> bool {
        // SAFETY: as in `of`.
        let all = unsafe { &*self.0.get() };
        all[(p.addr() >> LINE_SHIFT) & (all.len() - 1)].get() != 0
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
/// `c` must be a chunk of this thread's heap with no outstanding reference into a free slot, none of which
/// is listed.
#[cfg(feature = "hosted")]
unsafe fn release_granules<T>(c: NonNull<ChunkHdr<T>>, gs: usize) -> usize {
    let hdr = &mut *c.as_ptr();
    let (size, slots, bump) = (
        hdr.slot_size as usize,
        hdr.slots as usize,
        hdr.bump as usize,
    );
    let mut bytes = 0;
    for g in SLOTS_OFF.div_ceil(gs)..CHUNK_BYTES / gs {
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
        let there = hdr.released;
        let there = |i: &usize| slot_granule_mask(*i, size, gs) & there == 0;
        let all_free = (lo..=hi).filter(there).all(|i| is_free(slot(c, i)));
        if all_free && lumen_os::mmap::discard_pages(start_of(c.as_ptr()).add(start), gs) {
            for i in (lo..=hi).filter(there) {
                let p = slot(c, i);
                let (byte, bit) = vacancy(c.as_ptr(), p);
                *byte &= !bit;
                hdr.vacant[p.addr() % CHUNK_BYTES / BLOCK] -= 1;
                hdr.away += 1;
            }
            hdr.released |= 1 << g;
            bytes += gs;
        }
    }
    bytes
}

/// One slot class: its free list and chunks.
struct ClassHeap<T> {
    free: FreeList<T>,
    /// First slot of the current run whose line has not been reported yet.
    #[cfg(feature = "hosted")]
    unmarked: Cell<*mut u8>,
    /// The chunk of the block that slots are taken from, or null.
    cur: Cell<*mut ChunkHdr<T>>,
    /// The chunks before this index have no slots that were never handed out.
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
            #[cfg(feature = "hosted")]
            unmarked: Cell::new(core::ptr::null_mut()),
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

    /// A run stays in one block. Its bump pointer records every claim, including
    /// claims by native code. Publish that prefix before a walk or a change of run.
    #[cfg(feature = "hosted")]
    fn publish(&self, marks: &Marks) {
        let next = self.free.next.get();
        let first = self.unmarked.replace(next);
        if first == next {
            return;
        }
        let chunk = NonNull::new(header_in::<T>(first)).expect("an active run");
        let line = |addr: usize| (addr % CHUNK_BYTES) >> LINE_SHIFT;
        let last = next.addr() - self.free.stride.get();
        for mark in &marks.of(chunk)[line(first.addr())..=line(last)] {
            mark.set(1);
        }
    }

    /// Refill from slots starting in this block. Only fragmented blocks need links.
    fn refill(&self, _heap: &ObjHeap<T>) -> Result<(), SlabError> {
        #[cfg(feature = "hosted")]
        self.publish(&_heap.marks);
        debug_assert_eq!(self.free.next.get(), self.free.end.get());
        self.free.fresh.set(core::ptr::null_mut());
        let Some(c) = NonNull::new(self.cur.get()) else { return Ok(()) };
        // SAFETY: this heap owns the block. Each slot is committed before joining a run.
        unsafe {
            let hdr = &mut *c.as_ptr();
            let size = hdr.slot_size as usize;
            let block = self.free.block.get().addr() % CHUNK_BYTES;
            let from = |at: usize| at.saturating_sub(SLOTS_OFF).div_ceil(size);
            let stop = from(block + BLOCK).min(hdr.slots as usize);
            let bump = hdr.bump as usize;
            let vacant = &mut hdr.vacant[block / BLOCK];
            let (first, end) = if *vacant != 0 {
                let bits = c.as_ptr().cast::<u8>().add(HEADER + block / 128);
                let (first, end) = (from(block), stop.min(bump));
                let n = usize::from(core::mem::take(vacant));
                if n != end - first {
                    // List holes backwards, so popping still walks in address order.
                    let start = start_of(c.as_ptr());
                    for w in (0..BLOCK / 1024).rev() {
                        let addr = bits.cast::<u64>().add(w);
                        let mut word = u64::from_le(addr.read());
                        if word == 0 { continue; }
                        addr.write(0);
                        while word != 0 {
                            let bit = 63 - word.leading_zeros();
                            let at = block + w * 1024 + bit as usize * 16;
                            // The slot that starts in these 16 bytes.
                            let offset = if size.is_multiple_of(16) { at } else { SLOTS_OFF + from(at) * size };
                            self.free.push(start.add(offset).cast());
                            word ^= 1 << bit;
                        }
                    }
                    return Ok(());
                }
                bits.write_bytes(0, BLOCK / 128);
                (first, end)
            } else {
                if bump >= stop { return Ok(()); }
                #[cfg(all(windows, feature = "hosted"))]
                {
                    let end = SLOTS_OFF + (bump + 1) * size;
                    if end > hdr.committed as usize {
                        chunk_commit(hdr, c.as_ptr(), end)?;
                    }
                }
                let end = stop.min((hdr.committed as usize - SLOTS_OFF) / size);
                hdr.bump = end as u32;
                self.free.fresh.set(c.as_ptr());
                (bump, end)
            };
            self.free.stride.set(size);
            self.free.next.set(slot(c, first).cast());
            #[cfg(feature = "hosted")]
            self.unmarked.set(self.free.next.get());
            self.free.end.set(slot(c, end).cast());
            Ok(())
        }
    }

    /// Take slots from the block that starts at `block` from now on, or from none.
    fn turn_to(&self, block: *mut u8) {
        self.cur.set(if block.is_null() { core::ptr::null_mut() } else { header_in(block) });
        self.free.block.set(block);
    }

    /// The block that got ripe last of those that are known, else one of a chunk that has some, and then the
    /// first of that.
    fn take_ripe(&self) -> Option<*mut u8> {
        let list = &self.free;
        // SAFETY: chunks of this heap: when it gives one back it knows of no ripe ones.
        unsafe {
            while let Some(n) = list.count.get().checked_sub(1) {
                let block = list.recent[n % RECENT].replace(core::ptr::null_mut());
                list.count.set(if block.is_null() { 0 } else { n });
                if block.is_null() {
                    break;
                }
                let (c, bit) = (header_in::<T>(block), 1 << (block.addr() % CHUNK_BYTES / BLOCK));
                if (*c).ripe & bit != 0 {
                    (*c).ripe &= !bit;
                    return Some(block);
                }
            }
            while let Some(c) = NonNull::new(list.ripe.get()).map(NonNull::as_ptr) {
                if (*c).ripe != 0 {
                    let block = (*c).ripe.trailing_zeros() as usize;
                    (*c).ripe &= (*c).ripe - 1;
                    return Some(start_of(c).add(block * BLOCK));
                }
                (*c).waits = false;
                list.ripe.set((*c).next_ripe);
            }
        }
        None
    }

    /// The first block with slots that were never handed out.
    fn take_untouched(&self) -> Option<*mut u8> {
        let chunks = self.chunks();
        while let Some(&c) = chunks.get(self.next_bump.get()) {
            // SAFETY: a chunk of this heap.
            let hdr = unsafe { c.as_ref() };
            if hdr.bump < hdr.slots {
                return Some(block_of(slot(c, hdr.bump as usize)));
            }
            self.next_bump.set(self.next_bump.get() + 1);
        }
        None
    }

    /// Any block with a free slot. None is ripe.
    fn take_any(&self) -> Option<*mut u8> {
        self.chunks().iter().find_map(|&c| {
            // SAFETY: a chunk of this heap.
            let block = unsafe { c.as_ref() }.vacant.iter().position(|&n| n != 0)?;
            Some(start_of(c.as_ptr()).wrapping_add(block * BLOCK))
        })
    }

    /// Have no slot be listed, or soon: the chunks say which are free.
    fn settle(&self, _heap: &ObjHeap<T>) {
        #[cfg(feature = "hosted")]
        {
            self.publish(&_heap.marks);
            // The drain below returns unclaimed slots. It does not allocate them.
            self.unmarked.set(core::ptr::null_mut());
        }
        // The block in use counts as the others.
        let (c, block) = (self.cur.get(), self.free.block.get());
        self.turn_to(core::ptr::null_mut());
        // SAFETY: free slots of chunks of this heap.
        unsafe {
            if let Some(fresh) = NonNull::new(self.free.fresh.get()) {
                let end = initialized(fresh);
                (*fresh.as_ptr()).bump = end as u32;
                self.free.fresh.set(core::ptr::null_mut());
                self.free.next.set(self.free.end.get());
            }
            // Unclaimed swept slots go back to their bitmap along with the listed ones.
            while let Some(p) = self.free.take(|_| {}) {
                vacate(chunk_of(p), p);
            }
            self.free.next.set(core::ptr::null_mut());
            self.free.end.set(core::ptr::null_mut());
            if let Some(c) = NonNull::new(c) {
                let block = block.addr() % CHUNK_BYTES / BLOCK;
                if c.as_ref().vacant[block] >= c.as_ref().ripe_at {
                    ripen(c.as_ptr(), block);
                }
            }
        }
    }

    /// Forget which blocks are ripe, and find out for the chunks there are, whose first is the last to have
    /// its blocks taken.
    fn find_ripe<'c>(&self, chunks: impl Iterator<Item = &'c NonNull<ChunkHdr<T>>>)
    where
        T: 'c,
    {
        self.free.ripe.set(core::ptr::null_mut());
        self.free.count.set(0);
        for c in chunks {
            // SAFETY: a chunk of this heap.
            let hdr = unsafe { &mut *c.as_ptr() };
            hdr.ripe = (0..BLOCKS).filter(|&b| hdr.vacant[b] >= hdr.ripe_at).map(|b| 1 << b).sum();
            hdr.waits = hdr.ripe != 0;
            if hdr.waits {
                hdr.next_ripe = self.free.ripe.replace(c.as_ptr());
            }
        }
        self.next_bump.set(0);
        #[cfg(feature = "hosted")]
        self.next_released.set(0);
    }
}

/// Where the block of the slot `p` starts.
fn block_of<T>(p: *mut GcBox<T>) -> *mut u8 {
    p.cast::<u8>().map_addr(|addr| addr & !(BLOCK - 1))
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
    /// A large batch of dying boxes goes straight to the vacancy bits.
    /// Thinning or trimming the list would otherwise unlink them again.
    pub(crate) fn release_batch(&self, garbage: usize, release: impl FnOnce()) {
        if garbage < KEPT { return release(); }
        struct Sweep<'a, T>(&'a [ClassHeap<T>]);
        impl<T> Drop for Sweep<'_, T> {
            fn drop(&mut self) {
                for class in self.0 {
                    let pushed = &class.free.pushed;
                    pushed.set(pushed.get() - THIN_AT);
                }
            }
        }
        let classes = &self.classes[..T::SLOT_SIZES.len()];
        for class in classes {
            let pushed = &class.free.pushed;
            pushed.set(pushed.get() + THIN_AT);
        }
        let _sweep = Sweep(classes);
        release();
    }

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
            source.settle(other);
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
            source.find_ripe([].iter());
            target.settle(self);
            target.find_ripe(target.chunks().iter());
        }
        self.emptied
            .set(self.emptied.get().saturating_add(other.emptied.replace(0)));
        #[cfg(feature = "hosted")]
        other.purge_at.set(None);
    }

    #[cfg(all(feature = "aot-dynamic-base", not(feature = "hosted")))]
    pub(super) fn drops(&self) -> &Drops<T> {
        &self.drops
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
        let p = match self.claim(h) {
            Some(p) => p,
            None => self.alloc_slow(counters, class, max_bytes)?,
        };
        // A failed reservation has no slot whose eventual drop could undo this.
        counters.left.set(counters.left.get() - 1);
        Ok(p)
    }

    #[inline(always)]
    fn claim(&self, h: &ClassHeap<T>) -> Option<*mut GcBox<T>> {
        // A returned slot may lie outside the current run. Mark it immediately.
        let p = h.free.take(|_p| {
            #[cfg(feature = "hosted")]
            self.marks.set(_p);
        })?;
        if COUNTS {
            // SAFETY: both sources belong to this heap and pin the chunk.
            unsafe { (*chunk_of(p)).used += 1 };
        }
        Some(p)
    }

    /// The free list is empty: list more slots of the chunk they are taken from, or of another one that has
    /// some (or a new one), and take the first.
    #[cold]
    #[inline(never)]
    fn alloc_slow(
        &self,
        counters: &RealmCounters,
        class: usize,
        max_bytes: usize,
    ) -> Result<*mut GcBox<T>, SlabError> {
        let h = &self.classes[class];
        loop {
            h.refill(self)?;
            if let Some(p) = self.claim(h) {
                return Ok(p);
            }
            h.turn_to(core::ptr::null_mut());
            let next = h.take_ripe().or_else(|| h.take_untouched());
            #[cfg(feature = "hosted")]
            let next = next.or_else(|| self.relist_released(h).then(|| h.take_ripe()).flatten());
            let next = match next {
                Some(block) => block,
                None => self.add_chunk(counters, class, max_bytes)?,
            };
            h.turn_to(next);
        }
    }

    /// The first block of another chunk for `class`, or one that has some room if there may be no more.
    fn add_chunk(&self, counters: &RealmCounters, class: usize, max_bytes: usize) -> Result<*mut u8, SlabError> {
        let slot_size = T::SLOT_SIZES[class];
        let h = &self.classes[class];
        if max_bytes != usize::MAX && self.chunk_count() >= max_bytes / CHUNK_BYTES {
            if let Some(block) = h.take_any() {
                return Ok(block);
            }
            // This class has no room. A spare in a different class must
            // not cause a false out-of-memory error at the slab ceiling.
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
        let c = NonNull::new(header_in::<T>(raw.as_ptr())).ok_or(SlabError::OutOfMemory)?;
        let slots = ((CHUNK_BYTES - SLOTS_OFF) / slot_size) as u32;
        unsafe {
            c.as_ptr().write(ChunkHdr {
                free: &h.free,
                left: &counters.left,
                ripe: 0,
                ripe_at: (BLOCK / slot_size / RIPE_SHARE).max(1) as u16,
                waits: false,
                next_ripe: core::ptr::null_mut(),
                emptied: &self.emptied,
                #[cfg(feature = "hosted")]
                teardown: &self.teardown,
                used: 0,
                bump: 0,
                slot_size: slot_size as u32,
                slots,
                committed: committed as u32,
                released: 0,
                away: 0,
                vacant: [0; BLOCKS],
                #[cfg(not(feature = "hosted"))]
                drops: self.drops.clone(),
            });
            c.as_ptr().cast::<u8>().add(HEADER).write_bytes(0, VACANT_BYTES);
        };
        #[cfg(feature = "hosted")]
        {
            self.marks.reserve(counters, self.chunk_count() + 1, self.chunks());
            let slots = i64::from(slots);
            let first = if self.chunk_count() == 0 { SPARE_CHUNKS as i64 * slots } else { 0 };
            self.sparse.set(self.sparse.get() + slots - first);
        }
        chunks.push(c);
        #[cfg(feature = "hosted")]
        h.next_released.set(chunks.len());
        counters.chunk_added();
        Ok(block_of(slot(c, 0)))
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
            let end = if COUNTS && hdr.used == 0 { 0 } else { initialized(c) };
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
            if COUNTS && unsafe { c.as_ref().used } == 0 {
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
        self.each_young(|b| {
            // SAFETY: a live box.
            unsafe { (*b).gc_end_new() };
            f(b);
        });
    }

    /// Visit the live boxes that are new. The caller has them be so no more ([`GcBox::gc_end_new`]).
    #[cfg(feature = "hosted")]
    pub(crate) fn each_young(&self, mut f: impl FnMut(*mut GcBox<T>))
    where
        T: GcPayload,
    {
        for h in &self.classes {
            h.publish(&self.marks);
        }
        #[cfg(debug_assertions)]
        self.for_each_live(|b| {
            // SAFETY: a live box.
            let new = unsafe { (*b).gc_new() };
            debug_assert!(!new || self.marks.has(b), "a new box without a mark");
        });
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
                    if !is_free(b) && unsafe { (*b).strong.get() > 0 && (*b).gc_new() } {
                        f(b);
                    }
                }
            }
        }
        // Not before all of them are done: chunks may share marks.
        self.chunks().for_each(|c| self.marks.of(c).iter().for_each(|m| m.set(0)));
    }

    #[cfg(feature = "hosted")]
    pub(super) fn teardown(&self) -> &Teardown<T> {
        &self.teardown
    }

    /// How often chunks were given back or put in another order.
    #[cfg(feature = "hosted")]
    pub(crate) fn trims(&self) -> u32 {
        self.trims.get()
    }

    /// Return empty chunks to the system, keeping `keep` spares per class so a
    /// steady allocate/free cycle does not map and unmap chunks each time. The kept empty chunks
    /// start over as untouched, and slots are taken from the fullest of the ripe chunks first, so
    /// allocation refills dense chunks and sparse ones get a chance to drain and be returned.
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
        if self.chunk_count() > keep && self.empty_chunks() > keep {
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
            h.settle(self);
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
                    (hdr.bump, hdr.vacant, hdr.away, hdr.released) = (0, [0; BLOCKS], 0, 0);
                    // SAFETY: the bits of the chunk.
                    unsafe { c.as_ptr().cast::<u8>().add(HEADER).write_bytes(0, VACANT_BYTES) };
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
            // Trimming under pressure must not allocate a sorting buffer.
            #[cfg(feature = "aot-specialize")]
            fullest_first(chunks, |c| unsafe { c.as_ref().used });
            #[cfg(not(feature = "aot-specialize"))]
            chunks.sort_unstable_by_key(|c| core::cmp::Reverse(unsafe { c.as_ref().used }));
            h.find_ripe(chunks.iter().rev());
        }
        returned
    }

    /// Have the blocks of the first chunk with released granules be ripe, so that allocation reuses their
    /// slots before mapping a new chunk; touching them faults the pages back in, so later chunks stay
    /// released until this one fills. Whether there was one.
    #[cfg(feature = "hosted")]
    fn relist_released(&self, h: &ClassHeap<T>) -> bool {
        let gs = granule();
        for &c in &h.chunks()[h.next_released.get()..] {
            h.next_released.set(h.next_released.get() + 1);
            // SAFETY: a chunk of this heap.
            unsafe {
                let hdr = &mut *c.as_ptr();
                let released = core::mem::take(&mut hdr.released);
                if released == 0 {
                    continue;
                }
                hdr.away = 0;
                for i in 0..hdr.bump as usize {
                    if slot_granule_mask(i, hdr.slot_size as usize, gs) & released != 0 {
                        (*slot(c, i)).weak.set(0);
                        vacate(c.as_ptr(), slot(c, i));
                    }
                }
                return true;
            }
        }
        false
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
            if !self.trim_due(live) {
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

    /// Whether [`ObjHeap::trim_if_emptied`] has anything to look at.
    pub(super) fn trim_due(&self, live: i64) -> bool {
        #[cfg(feature = "hosted")]
        if PROFILE == Profile::Standard {
            return self.purge_at.get().map_or(live < self.sparse.get(), |at| web_time::Instant::now() >= at);
        }
        let _ = live;
        self.emptied.get() != 0
    }

    #[cold]
    #[inline(never)]
    #[cfg(feature = "hosted")]
    fn trim_if_emptied_slow(&self, live: i64, spare: usize) -> bool {
        match self.purge_at.get() {
            Some(_) => {
                self.purge_at.set(None);
                if self.empty_chunks() > spare {
                    self.trim(live, spare / 4);
                    return true;
                }
                self.note_sparse(live);
            }
            None => self.purge_at.set(Some(web_time::Instant::now() + PURGE_DELAY)),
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
        if COUNTS {
            // Claims count immediately and only the last weak release subtracts one.
            // SAFETY: all headers stay attached throughout this read-only walk.
            return self.chunks().filter(|c| unsafe { c.as_ref().used == 0 }).count();
        }
        self.classes.iter().for_each(|h| h.settle(self));
        self.chunks().filter(|&c| count(c) == 0).count()
    }

    /// Per slot class: `(chunks, slots in use, slots ever handed out, slot size)`.
    pub(crate) fn census(&self) -> [(usize, usize, usize, usize); MAX_CLASSES] {
        core::array::from_fn(|k| {
            let h = &self.classes[k];
            h.settle(self);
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
        #[cfg(not(target_arch = "wasm32"))]
        if lumen_common::fastalloc::is_ending() {
            return;
        }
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
            h.settle(self);
            for &c in h.chunks().iter() {
                if count(c) == 0 {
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

/// The bits of boxes that a walk comes past in the order of their addresses, or nearly so: they are written for
/// all of a [`WINDOW`] at once.
#[cfg(feature = "hosted")]
struct Bits<T> {
    /// One of the boxes that `bits` are of.
    near: *mut GcBox<T>,
    bits: u64,
}

/// What a word of bits is of, with one for every 16 bytes.
#[cfg(feature = "hosted")]
const WINDOW: usize = 64 * 16;

#[cfg(feature = "hosted")]
impl<T> Bits<T> {
    const fn new() -> Bits<T> {
        Bits { near: core::ptr::null_mut(), bits: 0 }
    }

    /// `write` gets the bits before that of `p` if they are of another window: the chunk, where the window is in
    /// it, and the bits.
    #[inline(always)]
    fn add(&mut self, p: *mut GcBox<T>, write: impl FnOnce(*mut ChunkHdr<T>, usize, u64)) {
        if (p.addr() ^ self.near.addr()) >= WINDOW {
            self.end(write);
            self.near = p;
        }
        self.bits |= 1 << (p.addr() / 16 % 64);
    }

    #[inline(always)]
    fn end(&mut self, write: impl FnOnce(*mut ChunkHdr<T>, usize, u64)) {
        let bits = core::mem::take(&mut self.bits);
        if bits != 0 {
            write(chunk_of(self.near), self.near.addr() % CHUNK_BYTES / WINDOW, bits);
        }
    }
}

/// Has the slots of dead boxes be free, all of them once it is dropped. What still refers to one may let go of it
/// as long as nothing takes the slot.
#[cfg(feature = "hosted")]
pub(super) struct Freed<T>(Bits<T>);

#[cfg(feature = "hosted")]
impl<T> Freed<T> {
    pub(super) const fn new() -> Freed<T> {
        Freed(Bits::new())
    }

    /// # Safety
    /// `p` must be a box allocated by [`ObjHeap::try_alloc`] whose chunk stays mapped meanwhile, whose value was
    /// dropped and which no weak handle refers to.
    #[inline(always)]
    pub(super) unsafe fn add(&mut self, p: *mut GcBox<T>) {
        (*p).strong.set(super::STRONG_STICKY);
        if COUNTS {
            note_dead(p);
            return free(p);
        }
        (*p).weak.set(0);
        self.0.add(p, |c, window, bits| Self::write(c, window, bits));
    }

    #[inline(always)]
    unsafe fn write(c: *mut ChunkHdr<T>, window: usize, bits: u64) {
        let word = c.cast::<u8>().add(HEADER).cast::<u64>().add(window);
        word.write(word.read() | bits.to_le());
        let more = bits.count_ones();
        let left = &*(*c).left;
        left.set(left.get() + i64::from(more));
        let block = window * WINDOW / BLOCK;
        let was = (*c).vacant[block];
        let n = was + more as u16;
        (*c).vacant[block] = n;
        if was < (*c).ripe_at && n >= (*c).ripe_at {
            ripen(c, block);
        }
    }
}

#[cfg(feature = "hosted")]
impl<T> Drop for Freed<T> {
    fn drop(&mut self) {
        // SAFETY: as in `add`.
        self.0.end(|c, window, bits| unsafe { Self::write(c, window, bits) });
    }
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

/// Have a box's slot be free. The value must already be dropped and both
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
    let list = &*c.free;
    if COUNTS {
        c.used -= 1;
        if c.used == 0 {
            let e = &*c.emptied;
            e.set(e.get().saturating_add(1));
        }
    }
    let n = list.pushed.get() + 1;
    if n < THIN_AT {
        list.push(p);
        list.pushed.set(n);
    } else if n == THIN_AT {
        list.push(p);
        list.thin();
    } else {
        // SAFETY: this is the last weak release, and the slot never joined the list.
        vacate(chunk, p);
    }
}
