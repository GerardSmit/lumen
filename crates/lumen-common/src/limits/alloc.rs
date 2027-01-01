//! A global allocator with a hard cap on live bytes, for test harness processes
//! that must die cleanly on a runaway program: an allocation past the cap returns null (so
//! `handle_alloc_error` aborts the process) before any memory is committed.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Caps what is allocated from `A`.
pub struct CappedAlloc<A = System> {
    inner: A,
    live: AtomicUsize,
    cap: AtomicUsize,
}

impl CappedAlloc {
    pub const fn new(cap: usize) -> CappedAlloc {
        CappedAlloc::over(System, cap)
    }
}

impl<A> CappedAlloc<A> {
    pub const fn over(inner: A, cap: usize) -> CappedAlloc<A> {
        CappedAlloc {
            inner,
            live: AtomicUsize::new(0),
            cap: AtomicUsize::new(cap),
        }
    }

    pub fn set_cap(&self, cap: usize) {
        self.cap.store(cap, Ordering::Relaxed);
    }

    /// Bytes currently allocated through this allocator.
    pub fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    fn reserve(&self, n: usize) -> bool {
        if self.live.fetch_add(n, Ordering::Relaxed) + n > self.cap.load(Ordering::Relaxed) {
            self.live.fetch_sub(n, Ordering::Relaxed);
            return false;
        }
        true
    }
}

// SAFETY: every call delegates to `inner`; the counters never affect layout or pointer validity.
unsafe impl<A: GlobalAlloc> GlobalAlloc for CappedAlloc<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.reserve(layout.size()) {
            return std::ptr::null_mut();
        }
        let p = self.inner.alloc(layout);
        if p.is_null() {
            self.live.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.inner.dealloc(ptr, layout);
        self.live.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old = layout.size();
        if new_size > old && !self.reserve(new_size - old) {
            return std::ptr::null_mut();
        }
        let p = self.inner.realloc(ptr, layout, new_size);
        if p.is_null() {
            if new_size > old {
                self.live.fetch_sub(new_size - old, Ordering::Relaxed);
            }
        } else if new_size < old {
            self.live.fetch_sub(old - new_size, Ordering::Relaxed);
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_refuses_and_counts() {
        let a = CappedAlloc::new(64);
        let small = Layout::from_size_align(32, 8).unwrap();
        // SAFETY: the layouts are valid and every successful allocation is freed with its layout.
        unsafe {
            let p = a.alloc(small);
            assert!(!p.is_null());
            assert_eq!(a.live(), 32);
            assert!(a.alloc(Layout::from_size_align(40, 8).unwrap()).is_null());
            assert!(a.realloc(p, small, 100).is_null());
            let q = a.realloc(p, small, 16);
            assert_eq!(a.live(), 16);
            a.dealloc(q, Layout::from_size_align(16, 8).unwrap());
        }
        assert_eq!(a.live(), 0);
    }

    // Refuse the backing request after the cap has admitted it. This tests a
    // different failure path from refusing an over-budget request up front.
    struct RefuseLarge;

    // SAFETY: null leaves the old allocation untouched. Successful requests
    // and their matching releases use the same layouts with System.
    unsafe impl GlobalAlloc for RefuseLarge {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.size() > 32 { return std::ptr::null_mut(); }
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[test]
    fn refused_growth_preserves_the_original_allocation_and_refunds_the_budget() {
        let a = CappedAlloc::over(RefuseLarge, 64);
        let half = Layout::from_size_align(32, 8).unwrap();
        let whole = Layout::from_size_align(64, 8).unwrap();
        // SAFETY: only initialized bytes of live blocks are read. A failed
        // resize leaves the allocation with its original layout.
        unsafe {
            assert!(a.alloc(whole).is_null());
            assert_eq!(a.live(), 0);
            let first = a.alloc(half);
            assert!(!first.is_null());
            first.write_bytes(91, half.size());
            assert!(a.realloc(first, half, whole.size()).is_null());
            assert_eq!(a.live(), 32);
            assert_eq!(std::slice::from_raw_parts(first, half.size()), &[91; 32]);
            let second = a.alloc_zeroed(half);
            assert!(!second.is_null());
            assert_eq!(std::slice::from_raw_parts(second, half.size()), &[0; 32]);
            assert_eq!(a.live(), 64);
            a.set_cap(16);
            assert!(a.alloc(half).is_null());
            a.dealloc(second, half);
            let small = a.realloc(first, half, 16);
            assert!(!small.is_null());
            assert_eq!(a.live(), 16);
            assert_eq!(std::slice::from_raw_parts(small, 16), &[91; 16]);
            a.dealloc(small, Layout::from_size_align(16, 8).unwrap());
        }
        assert_eq!(a.live(), 0);
    }
}
