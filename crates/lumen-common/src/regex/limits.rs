//! Interruption of a running match: the embedder's interrupt flag, script deadline and heap
//! budget, polled from the matcher's step check. Without `hosted` there is no embedder to poll
//! and a match is bounded by its own step and memory budget.

use crate::abort::Abort;

/// A match ran out of its backtracking budget (time or memory) and must fail the caller's
/// operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BacktrackLimit;

pub const BACKTRACK_LIMIT_MSG: &str = "Maximum regular expression backtracking exceeded";

#[cfg(feature = "hosted")]
mod host {
    use super::Abort;
    use crate::limits::{HeapBudget, StopFlags};
    use std::cell::{Cell, RefCell};

    thread_local! {
        static HOST_POLL: RefCell<(StopFlags, HeapBudget)> = const { RefCell::new((StopFlags::new(), HeapBudget::NONE)) };
        static ABORT: Cell<Abort> = const { Cell::new(Abort::None) };
    }

    /// Install the interrupt and deadline flags and the heap budget for this thread's matcher, which
    /// polls them at its step check.
    pub fn set_host_poll(stop: StopFlags, heap: HeapBudget) {
        HOST_POLL.with(|p| *p.borrow_mut() = (stop, heap));
    }

    /// The reason the last failed match was aborted (cleared by the read).
    pub fn take_abort() -> Abort {
        ABORT.with(|a| a.replace(Abort::None))
    }

    pub fn record_abort(abort: Abort) {
        ABORT.with(|a| a.set(abort));
    }

    /// Check the installed flags and heap budget; `pending` is the matcher's own backtrack memory
    /// not yet reflected in the allocator's count.
    pub fn poll(pending: usize) -> Abort {
        HOST_POLL.with(|p| {
            let (stop, heap) = &*p.borrow();
            match stop.poll() {
                Abort::None if heap.exceeded_by(pending) => Abort::Heap,
                abort => abort,
            }
        })
    }

    pub fn stack_exhausted() -> bool {
        crate::stack::exhausted()
    }
}

#[cfg(feature = "hosted")]
pub use host::{set_host_poll, take_abort};
#[cfg(feature = "hosted")]
pub(super) use host::{poll, record_abort, stack_exhausted};

#[cfg(not(feature = "hosted"))]
pub fn take_abort() -> Abort {
    Abort::None
}

#[cfg(not(feature = "hosted"))]
pub(super) fn record_abort(_: Abort) {}

#[cfg(not(feature = "hosted"))]
pub(super) fn poll(_: usize) -> Abort {
    Abort::None
}

/// Recursion is bounded by the pattern nesting limit where no stack bounds are known.
#[cfg(not(feature = "hosted"))]
pub(super) fn stack_exhausted() -> bool {
    false
}
