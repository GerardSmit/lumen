//! Size-class free lists in front of a backing allocator, with no threads and no OS: the core of
//! the hosted engine's `fastalloc`, and the cache a single-threaded no_std host puts in front of
//! its platform allocator.
//!
//! Small blocks (at most [`MAX_CLASS`] bytes, alignment at most [`STEP`]) are rounded up to a
//! [`STEP`]-byte class. A freed block joins an INTRUSIVE list: its first word points at the next
//! free block, so the lists never allocate. Every block of a class comes from the backing
//! allocator with the CLASS layout ([`class_layout`]), never the caller's exact one, so it can
//! serve any request of its class and the backing allocator's layout contract still holds.

use core::alloc::Layout;
use core::cell::Cell;

/// Largest block a class holds, in bytes.
pub const MAX_CLASS: usize = 1024;
/// Class granularity, also the largest alignment a class serves.
pub const STEP: usize = 16;
pub const CLASSES: usize = MAX_CLASS / STEP;

/// The class of a request, or None for one the backing allocator serves directly.
#[inline]
pub fn class_of(size: usize, align: usize) -> Option<usize> {
    if align <= STEP && size <= MAX_CLASS && size > 0 { Some(size.div_ceil(STEP) - 1) } else { None }
}

/// Bytes of every block of `class`.
#[inline]
pub const fn class_bytes(class: usize) -> usize { (class + 1) * STEP }

/// The layout every block of `class` has at the backing allocator.
#[inline]
pub fn class_layout(class: usize) -> Layout {
    // SAFETY: a non-zero multiple of STEP with STEP alignment is always valid.
    unsafe { Layout::from_size_align_unchecked(class_bytes(class), STEP) }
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
pub struct ClassLists {
    heads: [Cell<*mut u8>; CLASSES],
    counts: [Cell<usize>; CLASSES],
    bytes: Cell<usize>,
    caps: &'static [usize; CLASSES],
    total: usize,
}

impl ClassLists {
    /// Lists that keep at most `caps[class]` blocks of a class and `total` bytes in all.
    pub const fn new(caps: &'static [usize; CLASSES], total: usize) -> Self {
        Self {
            heads: [const { Cell::new(core::ptr::null_mut()) }; CLASSES],
            counts: [const { Cell::new(0) }; CLASSES],
            bytes: Cell::new(0),
            caps,
            total,
        }
    }

    /// A kept block of `class`, or null when its list is empty.
    #[inline(always)]
    pub fn take(&self, class: usize) -> *mut u8 {
        let p = self.heads[class].get();
        if !p.is_null() {
            // SAFETY: a kept block's first word links the next one.
            self.heads[class].set(unsafe { *(p as *mut *mut u8) });
            self.counts[class].set(self.counts[class].get() - 1);
            self.bytes.set(self.bytes.get() - class_bytes(class));
        }
        p
    }

    /// Keep the free block `p` of `class`. False when the lists are full: then the caller gives
    /// it back to the backing allocator.
    ///
    /// # Safety
    /// `p` came from the backing allocator with [`class_layout`]`(class)` and nothing uses it.
    #[inline(always)]
    pub unsafe fn keep(&self, class: usize, p: *mut u8) -> bool {
        let bytes = self.bytes.get() + class_bytes(class);
        if self.counts[class].get() >= self.caps[class] || bytes > self.total { return false; }
        *(p as *mut *mut u8) = self.heads[class].get();
        self.heads[class].set(p);
        self.counts[class].set(self.counts[class].get() + 1);
        self.bytes.set(bytes);
        true
    }

    /// Hand every kept block to `free` with its layout, leaving the lists empty.
    pub fn drain(&self, mut free: impl FnMut(*mut u8, Layout)) {
        for (class, head) in self.heads.iter().enumerate() {
            let mut p = head.replace(core::ptr::null_mut());
            self.counts[class].set(0);
            while !p.is_null() {
                // SAFETY: as in `take`.
                let next = unsafe { *(p as *mut *mut u8) };
                free(p, class_layout(class));
                p = next;
            }
        }
        self.bytes.set(0);
    }

    /// Blocks kept of `class`.
    pub fn count(&self, class: usize) -> usize { self.counts[class].get() }

    /// Bytes kept in all.
    pub fn bytes(&self) -> usize { self.bytes.get() }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut freed = alloc::vec::Vec::new();
        lists.drain(|p, layout| freed.push((p, layout.size())));
        assert_eq!(freed.len(), 2);
        assert!(freed.iter().all(|&(_, size)| size == 32));
        assert_eq!((lists.bytes(), lists.count(1)), (0, 0));
    }

    #[test]
    fn classes_round_up_to_the_step() {
        assert_eq!(class_of(1, 8), Some(0));
        assert_eq!(class_of(16, 16), Some(0));
        assert_eq!(class_of(17, 4), Some(1));
        assert_eq!(class_of(MAX_CLASS, 16), Some(CLASSES - 1));
        assert_eq!(class_of(MAX_CLASS + 1, 16), None);
        assert_eq!(class_of(16, 32), None);
        assert_eq!(class_of(0, 1), None);
        assert_eq!(class_layout(3).size(), 64);
    }
}
