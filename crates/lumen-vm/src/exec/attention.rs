//! Asking the code that runs on this OS thread for a safe point, from where its VM thread is out of
//! reach: an allocator that crossed a threshold in the middle of a native loop or call.

use crate::bytecode::debug::attn;
use std::cell::Cell;
use std::ptr::null_mut;

thread_local! {
    /// The attention word of the VM thread that runs here, or null.
    static RUNNING: Cell<*mut u32> = const { Cell::new(null_mut()) };
}

/// A VM thread runs until this is dropped.
pub(crate) struct Running(*mut u32);

impl Running {
    /// # Safety
    /// `word` stays valid until this is dropped, which happens in reverse order.
    #[inline(always)]
    pub(crate) unsafe fn new(word: *mut u32) -> Running {
        Running(RUNNING.replace(word))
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

#[cold]
#[inline(never)]
fn request(bit: u32) {
    let word = RUNNING.get();
    if !word.is_null() {
        // SAFETY: valid while its thread runs (`Running::new`), and native code reads it at its polls.
        unsafe { *word |= bit };
    }
}
