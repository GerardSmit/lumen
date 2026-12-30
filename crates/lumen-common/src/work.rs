//! What native code does for the script that runs on its thread, counted in ticks: a loop around natives
//! that work for long then ends its turn ([`TickBudget`](crate::limits::TickBudget)), and is interrupted,
//! about as soon as any other. Where no script counts, this does nothing.

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

#[cfg(feature = "hosted")]
mod host {
    use std::cell::Cell;
    use std::ptr::{null, null_mut};

    use super::Requests;

    /// Where the engine that runs a script keeps what it counts.
    #[derive(Clone, Copy)]
    pub struct Counters {
        pub requests: *const Requests,
        /// Ticks until it polls next, and how many there were at its last poll.
        pub left: *mut i32,
        pub had: *mut i32,
        /// Ticks of work that `left` does not count.
        pub worked: *mut u32,
        /// The bits of `requests` that ask for a poll when much was worked.
        pub asks: u32,
    }

    /// Ticks of work that are charged soon, however many are left.
    const MUCH: u32 = 1 << 12;
    /// Ticks of work that no loop goes on after, whoever counts them.
    const TOO_MUCH: u32 = 1 << 16;

    impl Counters {
        const NONE: Counters = Counters { requests: null(), left: null_mut(), had: null_mut(), worked: null_mut(), asks: 0 };
    }

    thread_local! {
        static RUNNING: Cell<Counters> = const { Cell::new(Counters::NONE) };
    }

    /// Those of the script that runs on this thread, all of them null when there is none.
    #[inline(always)]
    pub fn counters() -> Counters {
        RUNNING.get()
    }

    /// From now on the script that runs on this thread counts in `counters`. Returns those before.
    ///
    /// # Safety
    /// The pointers stay valid until this is called again with those before, and nothing holds a reference to what
    /// they point to while native code runs.
    #[inline(always)]
    pub unsafe fn count_in(counters: Counters) -> Counters {
        RUNNING.replace(counters)
    }

    /// Count `ticks`. They are charged at the next poll, which comes soon when there are many.
    #[cold]
    #[inline(never)]
    pub fn worked(ticks: u32) {
        let to = counters();
        if to.worked.is_null() {
            return;
        }
        // SAFETY: valid while the script runs (`count_in`).
        unsafe {
            let worked = (*to.worked).saturating_add(ticks);
            *to.worked = worked;
            if worked >= MUCH || i64::from(worked) >= i64::from(*to.left) {
                (*to.requests).add(if worked >= TOO_MUCH { super::POLL } else { to.asks });
            }
        }
    }
}

#[cfg(feature = "hosted")]
pub use host::{counters, count_in, worked, Counters};

#[cfg(not(feature = "hosted"))]
#[inline(always)]
pub fn worked(_: u32) {}

/// Bits that an engine looks at in every loop turn and call of a script. Only the thread that runs the script
/// changes them, except that another one may [ask](Requests::ask) for a poll; that can get lost when both do so at
/// once.
#[repr(transparent)]
#[derive(Debug, Default)]
pub struct Requests(AtomicU32);

/// The bit of [`Requests`] that asks for a poll at the next loop turn or call.
pub const POLL: u32 = 1;

impl Requests {
    #[inline(always)]
    pub fn get(&self) -> u32 {
        self.0.load(Relaxed)
    }

    #[inline(always)]
    pub fn add(&self, bits: u32) {
        self.0.store(self.get() | bits, Relaxed);
    }

    #[inline(always)]
    pub fn remove(&self, bits: u32) {
        self.0.store(self.get() & !bits, Relaxed);
    }

    /// From any thread: have the script poll at its next loop turn or call.
    pub fn ask(&self) {
        self.0.fetch_or(POLL, Relaxed);
    }
}

/// Bytes that take about as long as a tick to copy, compare or search.
const TICK: usize = 64;
/// Fewer bytes are not worth counting.
const LONG: usize = 1 << 10;

/// Copying, comparing or going through `n` bytes in one go.
#[inline(always)]
pub fn bytes(n: usize) {
    if n >= LONG {
        worked(u32::try_from(n / TICK).unwrap_or(u32::MAX));
    }
}

/// Something that takes about as long as `n` calls of a function.
#[inline(always)]
pub fn calls(n: usize) {
    worked(u32::try_from(n).unwrap_or(u32::MAX));
}

/// Making, reading or moving `n` values one by one.
#[inline(always)]
pub fn values(n: usize) {
    bytes(n.saturating_mul(64));
}

/// Looking at each of `n` bytes on its own.
#[inline(always)]
pub fn letters(n: usize) {
    bytes(n.saturating_mul(8));
}

/// Looking for `what` in `n` bytes.
#[inline(always)]
pub fn search(n: usize, what: &[u8]) {
    bytes(if what.len() > 1 { n.saturating_mul(4) } else { n });
}

/// Sorting `n` values without a function of the script.
pub fn sort(n: usize) {
    values(n.saturating_mul(n.max(1).ilog2() as usize));
}
