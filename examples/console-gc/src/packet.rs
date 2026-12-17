//! Borrow the native caller only for one mixed dispatch. The reader and
//! interpreter are in lumen-vm. This is a test host, not a loader API.
#[cfg(all(feature = "reload", not(test)))]
mod reload;

use lumen_vm::bytecode::portable::{package::*, Limits};

const IDENTITY: Identity = Identity {
    module: 74,
    adapter: 9,
    adapter_version: 1,
    layout: 17,
    fields: 1,
};
const UPDATE: Key = Key {
    module: IDENTITY.module,
    function: 6,
};

fn policy() -> Policy<'static> {
    Policy {
        identity: IDENTITY,
        dependencies: &[],
        entries: 2,
        services: NUMERIC,
        limits: Limits {
            registers: 4,
            words: 6,
            constants: 1,
        },
        staging: 512,
    }
}

/// # Safety
/// The C import passes its live borrowed module back during the native call.
#[no_mangle]
pub unsafe extern "C" fn lumen_packet_value(module: *const core::ffi::c_void, x: f64) -> f64 {
    let inputs = Inputs {
        arguments: &[x],
        captures: &[3.0],
        state: &[5.0],
    };
    // SAFETY: the C fixture can call only while the host holds the module.
    unsafe { &*module.cast::<Module>() }
        .call(UPDATE, inputs, &mut [0.0; 4])
        .unwrap_or(f64::NAN)
}

/// # Safety
/// The read-only image covers len bytes. The result buffer has six
/// writable bytes. The callback may not retain its argument.
#[no_mangle]
pub unsafe extern "C" fn lumen_packet_probe(
    data: *const u8,
    len: usize,
    codes: *mut u8,
    native: unsafe extern "C" fn(*const core::ffi::c_void) -> f64,
) -> u32 {
    // SAFETY: the caller passes the embedded test image and disjoint output.
    let bytes = unsafe { core::slice::from_raw_parts(data, len) };
    let checks = unsafe { &mut *codes.cast::<[u8; 6]>() };
    checks.fill(252);
    let policy = policy();
    if matches!(
        Module::load(
            bytes,
            Policy {
                services: 0,
                ..policy
            }
        ),
        Err(Error::Capability(NUMERIC))
    ) {
        checks[0] = 0;
    }
    let Ok(cost) = Module::cost(bytes, policy) else {
        return 6;
    };
    let Ok(staging) = cost.staging() else {
        return 6;
    };
    if matches!(
        Module::load(
            bytes,
            Policy {
                staging: staging - 1,
                ..policy
            }
        ),
        Err(Error::Budget)
    ) {
        checks[1] = 0;
    }
    if Module::load(&bytes[..bytes.len() - 1], policy).is_err() {
        checks[2] = 0;
    }
    let Ok(module) = Module::load(bytes, Policy { staging, ..policy }) else {
        return 6;
    };
    if module.reserved_bytes() == cost.decoded
        && module.describe(Key {
            module: 18,
            ..UPDATE
        }) == Err(Error::Entry)
    {
        checks[3] = 0;
    }
    let read = Key {
        function: 7,
        ..UPDATE
    };
    let inputs = Inputs {
        state: &[13.5],
        ..Inputs::default()
    };
    if module.call(read, inputs, &mut [0.0; 1]) == Ok(13.5) {
        checks[4] = 0;
    }
    // SAFETY: native only borrows this module for the duration of this call.
    if unsafe { native(core::ptr::from_ref(&module).cast()) } == 42.0 {
        checks[5] = 0;
    }
    6
}
