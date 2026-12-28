//! Asking the code that runs on this OS thread for a safe point, from where its VM thread is out of
//! reach: an allocator that crossed a threshold in the middle of a native loop or call, or a thread that
//! this one resumed.

use crate::bytecode::debug::attn;
use std::cell::Cell;
use std::ptr::null_mut;

/// The words of a VM thread that say when it polls next, or null.
#[derive(Clone, Copy)]
pub(crate) struct Polls {
    pub attention: *mut u32,
    /// `Thread::poll_in` and `Thread::poll_every`.
    pub left: *mut i32,
    pub had: *mut i32,
}

thread_local! {
    /// Those of the VM thread that runs here.
    static RUNNING: Cell<Polls> = const { Cell::new(Polls { attention: null_mut(), left: null_mut(), had: null_mut() }) };
}

/// A VM thread runs until this is dropped.
pub(crate) struct Running(Polls);

impl Running {
    /// # Safety
    /// The words stay valid until this is dropped, which happens in reverse order.
    #[inline(always)]
    pub(crate) unsafe fn new(polls: Polls) -> Running {
        Running(RUNNING.replace(polls))
    }
}

impl Drop for Running {
    #[inline(always)]
    fn drop(&mut self) {
        RUNNING.set(self.0);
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
    let polls = RUNNING.get();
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

#[cold]
#[inline(never)]
fn request(bit: u32) {
    let word = RUNNING.get().attention;
    if !word.is_null() {
        // SAFETY: valid while its thread runs (`Running::new`), and native code reads it at its polls.
        unsafe { *word |= bit };
    }
}
