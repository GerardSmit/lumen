//! One range of addresses for all code of a thread, in reach of short calls to the program's own
//! code. Code that runs often fills it from the start and code that rarely runs from the end, so
//! that the former is on as few pages and cache lines as it can be.
//!
//! Code in the range shares pages, and pages are writable while code is added: only the thread that
//! adds code may run any of it.

use super::sys;
use std::cell::RefCell;
use std::rc::Rc;

/// Address space only: pages cost memory once code is on them.
const LEN: usize = 64 << 20;
/// Code starts at a cache line.
const GRAIN: usize = 64;

pub(super) struct Region {
    base: *mut u8,
    spaces: RefCell<Spaces>,
}

impl Region {
    fn new() -> Option<Rc<Region>> {
        if cfg!(not(target_pointer_width = "64")) {
            return None;
        }
        // SAFETY: a fresh reservation; nothing else refers to it.
        let base = unsafe { sys::reserve(LEN, Region::new as *const () as usize) };
        (!base.is_null()).then(|| Rc::new(Region { base, spaces: RefCell::new(Spaces::new(LEN)) }))
    }

    /// The range of this thread.
    pub fn here() -> Option<Rc<Region>> {
        std::thread_local! {
            static HERE: RefCell<Option<Option<Rc<Region>>>> = const { RefCell::new(None) };
        }
        HERE.try_with(|h| h.borrow_mut().get_or_insert_with(Region::new).clone()).ok().flatten()
    }

    pub fn addresses(&self) -> std::ops::Range<u64> {
        self.base as u64..self.base as u64 + LEN as u64
    }

    /// Room for code that runs often and for code that rarely does.
    pub fn take(&self, lens: [usize; 2]) -> Option<[*mut u8; 2]> {
        let mut spaces = self.spaces.borrow_mut();
        let first = spaces.take(0, lens[0])?;
        let Some(second) = spaces.take(1, lens[1]) else {
            spaces.give(0, first, lens[0]);
            return None;
        };
        // SAFETY: both are within the reservation.
        Some([first, second].map(|at| unsafe { self.base.add(at) }))
    }

    pub fn give(&self, part: usize, at: *mut u8, len: usize) {
        self.spaces.borrow_mut().give(part, at as usize - self.base as usize, len);
    }

    /// The pages `len` bytes at `at` are on.
    fn pages(at: *mut u8, len: usize) -> (*mut u8, usize) {
        let page = super::host_page_size() as usize;
        let before = at as usize % page;
        (at.wrapping_sub(before), (before + len).next_multiple_of(page))
    }

    /// Make memory [`take`](Self::take) gave writable, until [`close`](Self::close).
    pub unsafe fn open(at: *mut u8, len: usize) -> bool {
        let (at, len) = Region::pages(at, len);
        len == 0 || sys::open(at, len)
    }

    pub unsafe fn close(at: *mut u8, len: usize) -> bool {
        let (at, len) = Region::pages(at, len);
        len == 0 || sys::make_exec(at, len)
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: all code in it keeps the region.
        unsafe { sys::free_exec(self.base, LEN) }
    }
}

/// The free parts of a range used from both ends.
struct Spaces {
    /// `(start, length)` between the used ones at either end, by address.
    free: [Vec<(usize, usize)>; 2],
    /// Nothing was ever used, or is any more, from `low` to `high`.
    low: usize,
    high: usize,
}

impl Spaces {
    fn new(len: usize) -> Spaces {
        Spaces { free: [Vec::new(), Vec::new()], low: 0, high: len }
    }

    fn take(&mut self, part: usize, len: usize) -> Option<usize> {
        let len = len.next_multiple_of(GRAIN);
        if len == 0 {
            return Some(if part == 0 { 0 } else { self.high });
        }
        let free = &mut self.free[part];
        if let Some(k) = free.iter().position(|f| f.1 >= len) {
            let (at, room) = free[k];
            if room == len {
                free.remove(k);
            } else {
                free[k] = (at + len, room - len);
            }
            return Some(at);
        }
        if self.high - self.low < len {
            return None;
        }
        if part == 0 {
            self.low += len;
            Some(self.low - len)
        } else {
            self.high -= len;
            Some(self.high)
        }
    }

    fn give(&mut self, part: usize, at: usize, len: usize) {
        let mut len = len.next_multiple_of(GRAIN);
        if len == 0 {
            return;
        }
        let mut at = at;
        let free = &mut self.free[part];
        let mut k = free.partition_point(|f| f.0 < at);
        if k < free.len() && at + len == free[k].0 {
            len += free.remove(k).1;
        }
        if k > 0 && free[k - 1].0 + free[k - 1].1 == at {
            k -= 1;
            let before = free.remove(k);
            (at, len) = (before.0, before.1 + len);
        }
        if part == 0 && at + len == self.low {
            self.low = at;
        } else if part == 1 && at == self.high {
            self.high = at + len;
        } else {
            free.insert(k, (at, len));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_are_used_again_and_join() {
        let mut s = Spaces::new(1024);
        let a = s.take(0, 100).unwrap();
        let b = s.take(0, 64).unwrap();
        let c = s.take(0, 1).unwrap();
        assert_eq!((a, b, c), (0, 128, 192));
        assert_eq!(s.take(1, 65), Some(896));
        assert_eq!(s.take(0, 1024), None);
        s.give(0, b, 64);
        assert_eq!(s.take(0, 65), Some(256));
        assert_eq!(s.take(0, 10), Some(128));
        s.give(0, b, 10);
        s.give(0, a, 100);
        assert_eq!(s.free[0], [(0, 192)]);
        s.give(0, 256, 65);
        s.give(0, c, 1);
        assert_eq!((s.low, s.free[0].len()), (0, 0));
        s.give(1, 896, 65);
        assert_eq!(s.high, 1024);
    }
}
