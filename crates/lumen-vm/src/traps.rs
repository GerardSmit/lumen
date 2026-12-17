//! Trap reporting for native modules. No allocation or platform dependencies.
use core::ptr::{addr_of_mut, write_volatile};

type Reporter = extern "C" fn(u32);

// A module has one owner thread. Even if a reporter returns, the
// trapped program cannot resume.
static mut REPORTER: Option<Reporter> = None;

#[no_mangle]
pub static mut LUMEN_TRAP_CODE: u32 = 0;

/// # Safety
/// Install on the sole mutator before execution. The reporter must remain
/// live until replaced and must neither unwind nor reenter the program.
#[no_mangle]
pub unsafe extern "C" fn lumen_set_trap_reporter(report: Option<Reporter>) {
    REPORTER = report;
}

/// # Safety
/// Called only on the owning thread, with no concurrent changes to the hook.
#[no_mangle]
pub unsafe extern "C" fn lumen_trap(code: u32) -> ! {
    write_volatile(addr_of_mut!(LUMEN_TRAP_CODE), code);
    let reporter = REPORTER;
    REPORTER = None;
    if let Some(report) = reporter {
        report(code);
    }
    loop {
        core::hint::spin_loop();
    }
}

type SiteReporter = extern "C" fn(u32, *const u8, *const u8);
static mut SITE_REPORTER: Option<SiteReporter> = None;

/// # Safety
/// Same ownership and lifetime rules as `lumen_set_trap_reporter`.
#[no_mangle]
pub unsafe extern "C" fn lumen_set_site_reporter(report: Option<SiteReporter>) {
    SITE_REPORTER = report;
}

/// # Safety
/// Only the owner may report a trap. The addresses are opaque diagnostic
/// values and may not be dereferenced.
#[no_mangle]
pub unsafe extern "C" fn lumen_trap_at(code: u32, pc: *const u8, ra: *const u8) -> ! {
    let report = SITE_REPORTER;
    SITE_REPORTER = None;
    write_volatile(addr_of_mut!(LUMEN_TRAP_CODE), code);
    if let Some(report) = report {
        report(code, pc, ra);
    }
    lumen_trap(code)
}
