//! What a program's data takes, for limits that hold whatever allocator the host has.
//!
//! A heap knows its objects, but not what they point to: text, the storage of tables, stacks. Of that,
//! [`made`] counts what a thread made, which costs next to nothing and says when a limit may have been
//! passed. What is really held is found by going through the data: [`strings`] adds up text that many
//! values share, [`Thread::bytes`](crate::bytecode::Thread::bytes) and
//! [`Proto::bytes`](crate::bytecode::Proto::bytes) tell the size of stacks and functions.

use std::cell::Cell;

pub use crate::string::strings_held as strings;

thread_local! {
    static MADE: Cell<usize> = const { Cell::new(0) };
}

/// The bytes that a block of `bytes` takes from an allocator.
#[inline]
pub const fn block(bytes: usize) -> usize {
    bytes.next_multiple_of(16)
}

/// Count `bytes` of data made on this thread, which is work for the script that runs.
#[inline(always)]
pub fn count(bytes: usize) {
    lumen_common::work::bytes(bytes);
    count_kept(bytes);
}

/// Count `bytes` of data that this thread made before, and that count from now on.
#[inline(always)]
pub fn count_kept(bytes: usize) {
    MADE.with(|made| made.set(made.get().saturating_add(bytes)));
}

/// The bytes counted on this thread since the last [`take`], also of data that is gone.
#[inline(always)]
pub fn made() -> usize {
    MADE.with(Cell::get)
}

/// [`made`], which starts again at 0.
pub fn take() -> usize {
    MADE.with(|made| made.replace(0))
}
