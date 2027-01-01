//! Size-class free lists in front of a backing allocator, with no threads and no OS: the core of
//! the hosted engine's `fastalloc`, and the cache a single-threaded no_std host puts in front of
//! its platform allocator.
//!
//! Small blocks (at most [`MAX_CLASS`] bytes, alignment at most [`STEP`]) are rounded up to a
//! [`STEP`]-byte class. A freed block joins an INTRUSIVE list: its first word points at the next
//! free block, so the lists never allocate. Every block of a class comes from the backing
//! allocator with the CLASS layout ([`class_layout`]), never the caller's exact one, so it can
//! serve any request of its class and the backing allocator's layout contract still holds.
//!
//! Above them are classes for blocks of up to [`MAX_LARGE`] bytes, four to each doubling, for a host
//! with the memory to round those up ([`large_class_of`]).

use core::alloc::Layout;
use core::cell::Cell;

/// Largest block a class holds, in bytes.
pub const MAX_CLASS: usize = 1024;
/// Class granularity, also the largest alignment a class serves.
pub const STEP: usize = 16;
/// The classes [`class_of`] gives.
pub const SMALL_CLASSES: usize = MAX_CLASS / STEP;
/// Largest block a class of [`large_class_of`] holds, in bytes.
pub const MAX_LARGE: usize = 1 << 20;
pub const CLASSES: usize = SMALL_CLASSES + 4 * (MAX_LARGE / MAX_CLASS).ilog2() as usize;

/// The class of a request, or None for one the backing allocator serves directly.
#[inline(always)]
pub fn class_of(size: usize, align: usize) -> Option<usize> {
    // The last byte gives the class directly. A zero size wraps outside the range.
    let last = size.wrapping_sub(1);
    if align <= STEP && last < MAX_CLASS { Some(last / STEP) } else { None }
}

/// The class of a request that is too large for [`class_of`], up to [`MAX_LARGE`] bytes.
#[inline]
pub fn large_class_of(size: usize, align: usize) -> Option<usize> {
    if align > STEP || size <= MAX_CLASS || size > MAX_LARGE {
        return None;
    }
    let step = (size - 1).ilog2() - 2;
    let doubling = (step + 2 - MAX_CLASS.ilog2()) as usize;
    Some(SMALL_CLASSES + 4 * doubling + (((size - 1) >> step) & 3))
}

/// Bytes of every block of `class`.
#[inline]
pub const fn class_bytes(class: usize) -> usize {
    if class < SMALL_CLASSES {
        return (class + 1) * STEP;
    }
    let (doubling, part) = ((class - SMALL_CLASSES) / 4, (class - SMALL_CLASSES) % 4);
    (part + 5) << (doubling + MAX_CLASS.ilog2() as usize - 2)
}

static BYTES: [u32; CLASSES] = {
    let mut bytes = [0; CLASSES];
    let mut class = 0;
    while class < CLASSES {
        bytes[class] = class_bytes(class) as u32;
        class += 1;
    }
    bytes
};

/// The layout every block of `class` has at the backing allocator.
#[inline]
pub fn class_layout(class: usize) -> Layout {
    // SAFETY: a non-zero multiple of STEP with STEP alignment is always valid.
    unsafe { Layout::from_size_align_unchecked(class_bytes(class), STEP) }
}

/// A block can stay in its class, or be resized by the backing allocator
/// when both layouts pass through unchanged. Crossing a class boundary
/// must use the front end for both allocation and release.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resize { Keep, Backing, Move }

#[inline]
pub fn resize(old: Option<usize>, new: Option<usize>) -> Resize {
    match (old, new) {
        (None, None) => Resize::Backing,
        (Some(a), Some(b)) if a == b => Resize::Keep,
        _ => Resize::Move,
    }
}

/// Replace a block through the same cache and accounting as ordinary requests.
///
/// # Safety
/// `ptr` owns the old layout. The callbacks obey the allocator contract for
/// the new and old layouts respectively, with disjoint live allocations.
#[inline]
pub unsafe fn move_block(
    ptr: *mut u8, old: Layout, new: Layout, allocate: impl FnOnce(Layout) -> *mut u8,
    free: impl FnOnce(*mut u8, Layout),
) -> *mut u8 {
    let next = allocate(new);
    if !next.is_null() {
        // SAFETY: both blocks are live and disjoint until the release.
        unsafe { core::ptr::copy_nonoverlapping(ptr, next, old.size().min(new.size())) };
        free(ptr, old);
    }
    next
}

/// Caps that let any one class fill all of `total` bytes.
pub const fn caps_within(total: usize) -> [usize; CLASSES] {
    let mut caps = [0; CLASSES];
    let mut class = 0;
    while class < CLASSES {
        caps[class] = total / class_bytes(class);
        class += 1;
    }
    caps
}

/// The free lists of one thread, or of a host that allocates on one thread only.
#[repr(C)]
pub struct ClassLists {
    // Keep the byte counter next to the caller's accounting and the smallest classes.
    bytes: Cell<usize>,
    caps: &'static [usize; CLASSES],
    total: usize,
    // Both words change on every hit. Keep a class together in the cache.
    lists: [Cell<(*mut u8, usize)>; CLASSES],
}

impl ClassLists {
    /// Lists that keep at most `caps[class]` blocks of a class and `total` bytes in all.
    pub const fn new(caps: &'static [usize; CLASSES], total: usize) -> Self {
        Self {
            bytes: Cell::new(0),
            caps,
            total,
            lists: [const { Cell::new((core::ptr::null_mut(), 0)) }; CLASSES],
        }
    }

    /// Whether no block is kept.
    pub fn is_empty(&self) -> bool {
        self.bytes.get() == 0
    }

    /// A kept block of `class`, or null when its list is empty.
    #[inline(always)]
    pub fn take(&self, class: usize) -> *mut u8 {
        let (p, n) = self.lists[class].get();
        if !p.is_null() {
            // SAFETY: a kept block's first word links the next one.
            let next = unsafe { *(p as *mut *mut u8) };
            self.lists[class].set((next, n - 1));
            self.bytes.set(self.bytes.get() - BYTES[class] as usize);
        }
        p
    }

    /// All kept blocks of `class`, linked by their first words, and how many: the list is empty then.
    pub fn take_all(&self, class: usize) -> (*mut u8, usize) {
        let list = self.lists[class].replace((core::ptr::null_mut(), 0));
        self.bytes.set(self.bytes.get() - list.1 * class_bytes(class));
        list
    }

    /// Keep `n` blocks linked from `head` in the empty list of `class`, whatever its cap.
    ///
    /// # Safety
    /// They are what [`ClassLists::take_all`] of `class` gave, and nothing uses them.
    pub unsafe fn put_all(&self, class: usize, head: *mut u8, n: usize) {
        debug_assert!(self.lists[class].get().0.is_null());
        self.lists[class].set((head, n));
        self.bytes.set(self.bytes.get() + n * class_bytes(class));
    }

    /// Keep the free block `p` of `class`. False when the lists are full: then the caller gives
    /// it back to the backing allocator.
    ///
    /// # Safety
    /// `p` came from the backing allocator with [`class_layout`]`(class)` and nothing uses it.
    #[inline(always)]
    pub unsafe fn keep(&self, class: usize, p: *mut u8) -> bool {
        let bytes = self.bytes.get() + BYTES[class] as usize;
        let (head, n) = self.lists[class].get();
        if n >= self.caps[class] || bytes > self.total { return false; }
        *(p as *mut *mut u8) = head;
        self.lists[class].set((p, n + 1));
        self.bytes.set(bytes);
        true
    }

    /// Hand every kept block to `free` with its layout, leaving the lists empty.
    pub fn drain(&self, free: impl FnMut(*mut u8, Layout)) {
        self.drain_to(0, free);
    }

    /// Release large blocks first, keeping up to `limit` bytes of the smaller classes.
    pub(crate) fn drain_to(&self, limit: usize, mut free: impl FnMut(*mut u8, Layout)) {
        for class in (0..CLASSES).rev() {
            while self.bytes() > limit {
                let p = self.take(class);
                if p.is_null() {
                    break;
                }
                free(p, class_layout(class));
            }
            if self.bytes() <= limit {
                break;
            }
        }
    }

    /// Blocks kept of `class`.
    pub fn count(&self, class: usize) -> usize { self.lists[class].get().1 }

    /// Bytes kept in all.
    pub fn bytes(&self) -> usize { self.bytes.get() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn resizing_respects_class_boundaries_and_failure_keeps_the_old_block() {
        let how = |a, b| resize(class_of(a, 8), class_of(b, 8));
        assert_eq!(how(17, 32), Resize::Keep);
        assert_eq!(how(32, 33), Resize::Move);
        assert_eq!(how(MAX_CLASS, 2 * MAX_CLASS), Resize::Move);
        assert_eq!(how(2 * MAX_CLASS, MAX_CLASS), Resize::Move);
        assert_eq!(how(2 * MAX_CLASS, 4 * MAX_CLASS), Resize::Backing);
        let mut src = [42u8; 32];
        let mut dst = [0u8; 64];
        let p = src.as_mut_ptr();
        let old = Layout::new::<[u8; 32]>();
        let new = Layout::new::<[u8; 64]>();
        let released = Cell::new(0);
        let free = |at, layout| {
            assert_eq!((at, layout), (p, old));
            released.set(released.get() + 1);
        };
        // SAFETY: separate arrays with the requested layouts, kept live here.
        unsafe {
            assert!(move_block(p, old, new, |_| core::ptr::null_mut(), free).is_null());
            assert_eq!((released.get(), src), (0, [42; 32]));
            let next = move_block(p, old, new, |_| dst.as_mut_ptr(), free);
            assert_eq!(next, dst.as_mut_ptr());
        }
        assert_eq!(released.get(), 1);
        assert_eq!(&dst[..32], &[42; 32]);
        assert_eq!(&dst[32..], &[0; 32]);
    }

    #[test]
    fn keeps_blocks_within_the_caps_and_the_budget() {
        static CAPS: [usize; CLASSES] = {
            let mut caps = [0; CLASSES];
            caps[0] = 2;
            caps[1] = 4;
            caps
        };
        let lists = ClassLists::new(&CAPS, 64);
        let mut blocks = [[0u64; 4]; 6];
        let mut at = blocks.iter_mut().map(|b| b.as_mut_ptr() as *mut u8);
        let (a, b, c) = (at.next().unwrap(), at.next().unwrap(), at.next().unwrap());
        unsafe {
            assert!(lists.keep(0, a) && lists.keep(0, b));
            assert!(!lists.keep(0, c), "class 0 holds two");
            let (d, e, f) = (at.next().unwrap(), at.next().unwrap(), at.next().unwrap());
            assert!(lists.keep(1, d));
            assert!(!lists.keep(1, e), "64 bytes in all");
            assert_eq!(lists.bytes(), 64);
            assert_eq!(lists.take(0), b);
            assert_eq!(lists.take(0), a);
            assert!(lists.take(0).is_null());
            assert!(lists.keep(1, f));
        }
        let mut freed = Vec::new();
        lists.drain(|p, layout| freed.push((p, layout.size())));
        assert_eq!(freed.len(), 2);
        assert!(freed.iter().all(|&(_, size)| size == 32));
        assert_eq!((lists.bytes(), lists.count(1)), (0, 0));
    }

    #[test]
    fn partial_drain_keeps_small_blocks_and_accounts_for_the_rest() {
        static CAPS: [usize; CLASSES] = caps_within(80);
        let lists = ClassLists::new(&CAPS, 80);
        let mut blocks = [[0u64; 4]; 3];
        let [a, b, c] = blocks.each_mut().map(|block| block.as_mut_ptr().cast::<u8>());
        // SAFETY: separate blocks large enough for each list, live through the drain.
        unsafe {
            assert!(lists.keep(0, a) && lists.keep(1, b) && lists.keep(1, c));
        }
        let mut freed = Vec::new();
        lists.drain_to(48, |p, l| freed.push((p, l.size())));
        assert_eq!(freed, [(c, 32)]);
        assert_eq!((lists.bytes(), lists.count(0), lists.count(1)), (48, 1, 1));
        lists.drain_to(47, |p, l| freed.push((p, l.size())));
        assert_eq!(lists.bytes(), 16);
        lists.drain(|p, l| freed.push((p, l.size())));
        assert_eq!(freed, [(c, 32), (b, 32), (a, 16)]);
        assert!(lists.is_empty());
    }

    #[test]
    fn classes_round_up_to_the_step() {
        assert_eq!(class_of(1, 8), Some(0));
        assert_eq!(class_of(16, 16), Some(0));
        assert_eq!(class_of(17, 4), Some(1));
        assert_eq!(class_of(MAX_CLASS, 16), Some(SMALL_CLASSES - 1));
        assert_eq!(class_of(MAX_CLASS + 1, 16), None);
        assert_eq!(class_of(16, 32), None);
        assert_eq!(class_of(0, 1), None);
        assert_eq!(class_of(usize::MAX, STEP), None);
        for size in 1..=MAX_CLASS {
            assert_eq!(class_of(size, STEP), Some(size.div_ceil(STEP) - 1));
        }
        assert_eq!(class_layout(3).size(), 64);
    }

    #[test]
    fn large_classes_hold_what_they_are_for() {
        assert_eq!(large_class_of(MAX_CLASS, 16), None);
        assert_eq!(large_class_of(MAX_LARGE + 1, 16), None);
        assert_eq!(large_class_of(MAX_CLASS + 1, 16), Some(SMALL_CLASSES));
        assert_eq!(large_class_of(MAX_LARGE, 16), Some(CLASSES - 1));
        for class in SMALL_CLASSES..CLASSES {
            let (below, bytes) = (class_bytes(class - 1), class_bytes(class));
            assert!(below < bytes && bytes <= below + below / 4);
            assert_eq!(large_class_of(bytes, 16), Some(class));
            assert_eq!(large_class_of(below + 1, 16), Some(class));
        }
    }

    #[test]
    fn a_list_moves_as_a_whole() {
        static CAPS: [usize; CLASSES] = caps_within(1024);
        let (from, to) = (ClassLists::new(&CAPS, 1024), ClassLists::new(&CAPS, 1024));
        let mut blocks = [[0u64; 2]; 3];
        let at = blocks.each_mut().map(|b| b.as_mut_ptr().cast::<u8>());
        unsafe {
            assert!(at.iter().all(|&p| from.keep(0, p)));
            let (head, n) = from.take_all(0);
            assert_eq!((n, from.bytes(), from.count(0)), (3, 0, 0));
            to.put_all(0, head, n);
        }
        assert_eq!((to.count(0), to.bytes()), (3, 48));
        assert_eq!([to.take(0), to.take(0), to.take(0), to.take(0)], [at[2], at[1], at[0], core::ptr::null_mut()]);
    }
}
