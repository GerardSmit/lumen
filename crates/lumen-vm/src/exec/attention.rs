//! Asking the code that runs on this OS thread for a safe point, from where its VM thread is out of
//! reach: an allocator that crossed a threshold in the middle of a native loop or call, or a thread that
//! this one resumed.

use lumen_common::work::{count_in, counters, Counters, Requests};
use lumen_os::sched::remind;

use crate::bytecode::debug::attn;

/// The VM thread that counts in some [`Counters`] runs on this OS thread until this is dropped.
pub(crate) struct Running {
    before: Counters,
    reminded: Option<*const Requests>,
}

impl Running {
    /// With `asked` the thread is asked to poll about every millisecond, whatever it does in between.
    ///
    /// # Safety
    /// The pointers stay valid until this is dropped, which happens in reverse order, and nothing holds a
    /// reference to what they point to while native code runs.
    #[inline(always)]
    pub(crate) unsafe fn new(counters: Counters, asked: bool) -> Running {
        let before = count_in(counters);
        let other = before.requests != counters.requests;
        Running { before, reminded: (asked && other).then(|| remind(counters.requests)) }
    }
}

impl Drop for Running {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: what ran before goes on, and is valid until its own guard is dropped.
        unsafe {
            if let Some(requests) = self.reminded {
                remind(requests);
            }
            count_in(self.before);
        }
    }
}

/// Have [`Lang::safepoint`](crate::bytecode::Lang::safepoint) run at the next call or loop turn of the
/// innermost VM thread that runs here, if any does.
pub fn request_safepoint() {
    request(attn::POLL);
}

/// [`request_safepoint`] for what can wait: a loop does not leave its native code for it.
pub fn suggest_safepoint() {
    request(attn::SOON);
}

/// Have the innermost VM thread that runs here poll once it ran `ticks` in all since its last poll, if it
/// would do so later.
pub(crate) fn poll_within(ticks: i32) {
    let polls = counters();
    if polls.left.is_null() {
        return;
    }
    // SAFETY: valid while its thread runs (`Running::new`), and native code reads them at its polls.
    unsafe {
        let ran = (*polls.had - *polls.left).max(0);
        let left = ticks.saturating_sub(ran).max(1);
        if left < *polls.left {
            *polls.had += left - *polls.left;
            *polls.left = left;
        }
    }
}

/// Ticks that the innermost VM thread that runs here was not charged for yet, when it is asked to poll.
pub(crate) fn unpolled() -> Option<u64> {
    let polls = counters();
    // SAFETY: valid while its thread runs (`Running::new`).
    let asked = unsafe { polls.requests.as_ref() }.is_some_and(|requests| requests.get() & attn::POLL != 0);
    // SAFETY: as above.
    asked.then(|| unsafe { (*polls.had - *polls.left).max(0) as u64 + u64::from(*polls.worked) })
}

#[cold]
#[inline(never)]
fn request(bit: u32) {
    // SAFETY: valid while its thread runs (`Running::new`).
    if let Some(requests) = unsafe { counters().requests.as_ref() } {
        requests.add(bit);
    }
}
