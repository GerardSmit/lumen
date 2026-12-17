//! Test-only safe-point driver for eight complete module versions.
use super::{policy, IDENTITY, UPDATE};
use crate::platform::live_bytes;
use core::{ffi::c_void, mem::size_of};
use lumen_vm::{
    bytecode::portable::{
        package::{
            reload::{Budget, Slot},
            *,
        },
        Limits,
    },
    exec::{Resume, Suspend},
};

const PAUSED: Key = Key {
    module: IDENTITY.module,
    function: 8,
};
const CHECKS: usize = 8;
const VERSIONS: usize = 9;
type Native = unsafe extern "C" fn(*const c_void) -> f64;

fn inputs() -> Inputs<'static> {
    Inputs {
        arguments: &[5.0],
        captures: &[3.0],
        state: &[5.0],
    }
}

/// # Safety
/// The native caller borrows a live slot for exactly one synchronous call.
#[no_mangle]
pub unsafe extern "C" fn lumen_packet_version_value(active: *const c_void, x: f64) -> f64 {
    let inputs = Inputs {
        arguments: &[x],
        ..inputs()
    };
    // SAFETY: this is the slot passed through invoke, never retained.
    unsafe { &*active.cast::<Slot>() }
        .call(UPDATE, inputs, &mut [0.0; 4])
        .unwrap_or(f64::NAN)
}

fn run(images: &[&[u8]; VERSIONS], codes: &mut [u8; CHECKS], native: Native) -> Result<(), Error> {
    let policy = Policy {
        services: NUMERIC | GENERATOR,
        staging: 640,
        entries: 3,
        limits: Limits {
            registers: 5,
            words: 12,
            constants: 1,
        },
        ..policy()
    };
    let cost = Module::cost(images[0], policy)?;
    let mut budget = Budget {
        bytes: 0,
        retired: 1,
        owners: 2,
    };
    // Allow one full incoming module while a closure and generator are
    // both active. Three simultaneous module generations will not fit.
    budget.bytes = budget.table_bytes()? + cost.decoded + cost.staging()? + 5 * size_of::<f64>();
    let initial = live_bytes();
    let slot = Slot::install(images[0], policy, budget)?;
    let invoke = || {
        let _guard = slot.native_borrow()?;
        // SAFETY: this test callback may borrow the slot only until it returns.
        Ok::<f64, Error>(unsafe { native(core::ptr::from_ref(&slot).cast()) })
    };
    let base = slot.usage().resident();
    // Check the global allocator independently from the slot's ledger.
    let balanced = || live_bytes() == initial + slot.usage().resident();
    let truncated = images[1].split_last().ok_or(Error::Entry)?.1;
    if balanced() && invoke()? == 42.0 && slot.stage(truncated).is_err() && invoke()? == 42.0 {
        codes[0] = 0;
    }
    if slot.stage(images[8]).err() == Some(Error::Incompatible) && invoke()? == 42.0 {
        codes[1] = 0;
    }
    {
        let _borrow = slot.native_borrow()?;
        if slot.stage(images[1])?.publish_at_safe_point() == Err(Error::Busy)
            && slot.usage().resident() == base
            && invoke()? == 42.0
        {
            codes[2] = 0;
        }
    }
    let old = slot.bind(UPDATE, &[3.0])?;
    let mut parked = slot.generator(PAUSED, inputs())?;
    if !matches!(parked.resume(Resume::Next(0.0))?, Suspend::Yield(8.0)) {
        return Err(Error::Entry);
    }
    let pending = slot.stage(images[1])?;
    if balanced()
        && invoke()? == 42.0
        && pending.publish_at_safe_point()? == 2
        && balanced()
        && invoke()? == 44.0
    {
        codes[3] = 0;
    }
    if slot.stage(images[2]).err() == Some(Error::Budget)
        && slot.usage().peak == budget.bytes
        && slot.generation() == 2
        && invoke()? == 44.0
    {
        codes[4] = 0;
    }
    if old.call(&[5.0], &[5.0], &mut [0.0; 4])? == 21.0 && slot.usage().retired_count == 1 {
        codes[5] = 0;
    }
    drop(old);
    if slot.usage().retired_count == 1
        && matches!(parked.resume(Resume::Next(10.0))?, Suspend::Done(16.0))
        && slot.usage().resident() == base
        && balanced()
    {
        codes[6] = 0;
    }
    let mut state = 5.0;
    for (i, image) in images[2..8].iter().enumerate() {
        let n = (i + 3) as u32;
        let before = state;
        if slot.stage(image)?.publish_at_safe_point()? != n
            || slot.usage().resident() != base
            || !balanced()
            || invoke()? != 40.0 + 2.0 * n as f64
        {
            return Err(Error::Entry);
        }
        let args = Inputs {
            state: &[before],
            ..inputs()
        };
        state = slot.call(UPDATE, args, &mut [0.0; 4])?;
        if state != before + 15.0 + n as f64 {
            return Err(Error::Entry);
        }
    }
    if state == 128.0 && slot.generation() == 8 && slot.usage().resident() == base {
        codes[7] = 0;
    }
    Ok(())
}

/// # Safety
/// The table holds nine non-null byte ranges of the given common length.
/// The output names eight writable bytes. The callback obeys the contract
/// in packet/driver.c and never retains any pointer.
#[no_mangle]
pub unsafe extern "C" fn lumen_packet_reload(
    images: *const *const u8,
    len: usize,
    codes: *mut u8,
    native: Native,
) -> u32 {
    // SAFETY: the C test declares all three arrays and their extents.
    let pointers = unsafe { &*images.cast::<[*const u8; VERSIONS]>() };
    let images = pointers.map(|data| unsafe { core::slice::from_raw_parts(data, len) });
    let checks = unsafe { &mut *codes.cast::<[u8; CHECKS]>() };
    // Multiple sessions require the scene arena to reset after the last
    // module is dropped. It only reclaims the whole region at that point.
    let initial = live_bytes();
    for _ in 0..4 {
        checks.fill(252);
        if run(&images, checks, native).is_err() || live_bytes() != initial {
            checks[CHECKS - 1] = 252;
            break;
        }
        if checks.iter().any(|&v| v != 0) {
            break;
        }
    }
    CHECKS as u32
}
