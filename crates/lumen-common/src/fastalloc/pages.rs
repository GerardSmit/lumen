//! Large scratch buffers pass through several threads and size classes as
//! they grow. A system malloc region can stay resident long after its last
//! buffer goes. The JIT host provides anonymous pages for those requests.

use super::super::classlists::STEP;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::OnceLock;

// Unmapping smaller buffers costs more than keeping them in the size classes.
const FIRST: usize = 32 * 1024;
const ALIGN: usize = 2 * STEP;

struct Pages {
    allocate: unsafe fn(usize) -> *mut u8,
    release: unsafe fn(*mut u8, usize),
}

static PAGES: OnceLock<Pages> = OnceLock::new();

/// Supply zeroed pages for large blocks. The first provider lasts for the
/// process. Earlier allocations and cached blocks keep their original owner.
///
/// # Safety
/// For a nonzero length, `allocate` gives exclusive, writable, zeroed storage
/// aligned to at least 32 bytes or null on failure. `release` accepts its
/// pointer and the original length on any thread. Both must be safe inside
/// the global allocator: no recursion, unwinding or reliance on live TLS.
pub unsafe fn install_page_source(allocate: unsafe fn(usize) -> *mut u8, release: unsafe fn(*mut u8, usize)) {
    let _ = PAGES.set(Pages { allocate, release });
}

pub(super) struct Backing;

fn large(layout: Layout) -> bool {
    layout.size() >= FIRST && layout.align() <= STEP
}

// Before a provider is installed, make the returned pointer distinguishable
// from a page base. Only those system blocks need padding. A header on every
// mapping would touch an extra page for a power-of-two buffer.
fn padded(layout: Layout) -> Option<Layout> {
    Layout::from_size_align(layout.size().checked_add(STEP)?, ALIGN).ok()
}

unsafe fn take(layout: Layout, pages: Option<&Pages>, zero: bool) -> *mut u8 {
    if let Some(pages) = pages {
        // SAFETY: the provider guarantees zeroed pages with at least ALIGN alignment.
        return unsafe { (pages.allocate)(layout.size()) };
    }
    let Some(block) = padded(layout) else { return std::ptr::null_mut() };
    // SAFETY: the layout has room for the original request following STEP extra bytes.
    let p = unsafe { if zero { System.alloc_zeroed(block) } else { System.alloc(block) } };
    if p.is_null() { p } else { unsafe { p.add(STEP) } }
}

unsafe fn give(p: *mut u8, layout: Layout, pages: Option<&Pages>) {
    if p.addr() % ALIGN == 0 {
        // SAFETY: only the installed provider returns such an address for a large block.
        unsafe { (pages.unwrap_unchecked().release)(p, layout.size()) };
    } else {
        // SAFETY: take succeeded with this layout and skipped exactly STEP bytes.
        unsafe { System.dealloc(p.sub(STEP), padded(layout).unwrap_unchecked()) };
    }
}

// SAFETY: the layout distinguishes the pass-through requests, and for each
// large block the pointer distinguishes its backing even after a handover.
unsafe impl GlobalAlloc for Backing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if large(layout) { unsafe { take(layout, PAGES.get(), false) } } else { unsafe { System.alloc(layout) } }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if large(layout) { unsafe { take(layout, PAGES.get(), true) } } else { unsafe { System.alloc_zeroed(layout) } }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        if large(layout) { unsafe { give(p, layout, PAGES.get()) } } else { unsafe { System.dealloc(p, layout) } }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: realloc requires a valid new layout with unchanged alignment.
        let new = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        if !large(layout) && !large(new) {
            return unsafe { System.realloc(p, layout, size) };
        }
        // SAFETY: allocation and release both select the backing of their own layout.
        unsafe { crate::classlists::move_block(p, layout, new, |l| self.alloc(l), |p, l| self.dealloc(p, l)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preexisting_blocks_and_pages_go_back_to_their_own_source() {
        unsafe fn allocate(size: usize) -> *mut u8 {
            unsafe { System.alloc_zeroed(Layout::from_size_align(size, ALIGN).unwrap()) }
        }
        unsafe fn release(p: *mut u8, size: usize) {
            unsafe { System.dealloc(p, Layout::from_size_align(size, ALIGN).unwrap()) }
        }
        let source = Pages { allocate, release };
        for size in [FIRST, FIRST + 1, 2 * FIRST] {
            let layout = Layout::from_size_align(size, STEP).unwrap();
            for before in [None, Some(&source)] {
                // SAFETY: both test sources provide storage for the entire layout.
                unsafe {
                    let p = take(layout, before, true);
                    assert!(!p.is_null());
                    assert_eq!(p.addr() % STEP, 0);
                    assert_eq!(p.addr() % ALIGN == 0, before.is_some());
                    assert!(std::slice::from_raw_parts(p, size).iter().all(|&b| b == 0));
                    p.add(size - 1).write(71);
                    give(p, layout, Some(&source));
                }
            }
        }
    }
}
