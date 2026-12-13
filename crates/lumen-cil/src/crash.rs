//! A fatal-fault reporter: a hardware fault inside the VM or a native must not end the process
//! silently. On Windows a vectored exception handler prints what faulted and the native being
//! called, then exits with code 134 (the code of an unhandled managed exception). Other platforms
//! already report a fault through the shell (`Segmentation fault`).

use std::sync::atomic::{AtomicUsize, Ordering};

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
    // SAFETY: `note_native` stored a `&'static`-lived native name (native function objects live as long as the runtime).
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p as *const u8, n) }).into_owned()
}

#[cfg(windows)]
mod imp {
    use super::last_native;

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *mut ExceptionRecord,
        address: *mut u8,
    }

    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut u8,
    }

    extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut u8;
        fn ExitProcess(code: u32) -> !;
    }

    const FATAL: [u32; 5] = [0xC000_0005, 0xC000_001D, 0xC000_0096, 0xC000_0094, 0xC000_0025];

    unsafe extern "system" fn handler(p: *mut ExceptionPointers) -> i32 {
        let rec = &*(*p).record;
        if FATAL.contains(&rec.code) {
            eprintln!("Fatal error. Hardware fault 0x{:08X} at address {:p} (last native: {})", rec.code, rec.address, last_native());
            ExitProcess(134);
        }
        0
    }

    pub fn install() {
        // SAFETY: registers a process-wide handler once; it only prints and exits.
        unsafe { AddVectoredExceptionHandler(0, handler) };
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn install() {}
}

/// Report hardware faults instead of dying silently.
pub fn install() {
    imp::install();
}
