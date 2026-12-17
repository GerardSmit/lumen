//! Optional, thread-local execution counters. A VM entry counts one transfer
//! from the interpreter to LLVM, even if native bodies then call one another.
//! Numeric call attempts and successes are measured in the generated paths.
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub installed: u64,
    pub unavailable: u64,
    pub unmatched: u64,
    pub entries: u64,
    pub completed: u64,
    pub resumed: u64,
    pub guard_failures: u64,
    pub exceptions: u64,
    pub suspended: u64,
    pub numeric_sites: u64,
    pub numeric_attempts: u64,
    pub numeric_calls: u64,
    /// Direct tail transfers into an installed LLVM body. These do not
    /// start a new interval between the interpreter and native code.
    pub tail_calls: u64,
}

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static TOTALS: RefCell<Stats> = RefCell::new(Stats::default());
}

/// Start a fresh interval on this VM thread, or stop collecting.
pub fn set_stats(enabled: bool) {
    TOTALS.with(|s| *s.borrow_mut() = Stats::default());
    ACTIVE.with(|s| s.set(enabled));
}

/// Snapshot through the last completed native transition on this thread.
pub fn stats() -> Option<Stats> {
    ACTIVE.with(|s| s.get()).then(|| TOTALS.with(|s| *s.borrow()))
}

#[inline]
pub(in crate::bytecode::jit) fn count(f: impl FnOnce(&mut Stats)) {
    if ACTIVE.with(|s| s.get()) {
        TOTALS.with(|s| f(&mut s.borrow_mut()));
    }
}

/// Under JIT logging plus statistics, a native caller can reach an LLVM
/// entry without a trip through the interpreter. Log it once using the
/// same flag as VM transfers. This does not increment the VM entry count.
///
/// # Safety
/// The instrumented prologue receives its own live VM frame. Its chunk
/// remains rooted by the closure until the callee returns.
pub(in crate::bytecode::jit) unsafe extern "C" fn observe<L: crate::bytecode::Lang>(
    frame: *mut super::super::Frame<L>,
) {
    let p = unsafe { &*(*frame).chunk };
    let body = p.jit.native.try_borrow().ok().and_then(|n| {
        n.as_ref().filter(|n| n.llvm && n.log_image_entry.get()).cloned()
    });
    if let Some(body) = body {
        body.log_first_entry(&p.name, 0);
    }
}

pub(in crate::bytecode::jit) fn exit(name: &str, pc: usize, kind: u64) {
    use super::super::{EXIT_DONE, EXIT_ENTRY_FAIL, EXIT_RESUME, EXIT_RETURN, EXIT_SUSPEND, EXIT_THROW};
    let mut trace = false;
    count(|s| {
        s.entries += 1;
        match kind {
            EXIT_DONE | EXIT_RETURN => s.completed += 1,
            EXIT_RESUME => s.resumed += 1,
            EXIT_ENTRY_FAIL => s.guard_failures += 1,
            EXIT_THROW => s.exceptions += 1,
            EXIT_SUSPEND => s.suspended += 1,
            _ => {}
        }
        trace = matches!(kind, EXIT_RESUME | EXIT_ENTRY_FAIL) && s.resumed + s.guard_failures <= 8;
    });
    if trace && super::super::log_enabled() {
        let why = if kind == EXIT_RESUME { "interpreter resume" } else { "entry guard miss" };
        super::super::log(format_args!("{name}: LLVM {why} at pc {pc}"));
    }
}
