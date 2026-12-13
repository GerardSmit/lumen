//! The CLR-style report for a fatal hardware fault: what faulted and which native was running.
//! The hook itself (a vectored handler or a signal handler that never steals faults the JIT guard
//! handles) is `lumen_os::fault`.

use std::sync::atomic::{AtomicUsize, Ordering};

use lumen_os::fault::Fault;

static NATIVE_PTR: AtomicUsize = AtomicUsize::new(0);
static NATIVE_LEN: AtomicUsize = AtomicUsize::new(0);

/// Remember the native about to run, for the fault report.
#[inline(always)]
pub fn note_native(name: &str) {
    NATIVE_PTR.store(name.as_ptr() as usize, Ordering::Relaxed);
    NATIVE_LEN.store(name.len(), Ordering::Relaxed);
}

fn last_native() -> String {
    let (p, n) = (NATIVE_PTR.load(Ordering::Relaxed), NATIVE_LEN.load(Ordering::Relaxed));
    if p == 0 {
        return "none".into();
    }
    // SAFETY: `note_native` stored the name of a native function object, which lives as long as the runtime.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p as *const u8, n) }).into_owned()
}

fn report(f: &Fault) -> i32 {
    eprintln!("Fatal error. Hardware fault 0x{:08X} at address 0x{:x} (last native: {})", f.code, f.address, last_native());
    134
}

/// Report hardware faults instead of dying silently; exit code 134, like an unhandled managed exception.
pub fn install() {
    lumen_os::fault::install_fatal_hook(report);
}
