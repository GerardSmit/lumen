//! The pending exception is a root, outside the payload graph. It survives
//! a collection poll and consumes no allocation, including at the heap limit.
//! A handler must claim the old outcome before running a replacement cleanup.
use super::*;

#[derive(Clone)]
pub(super) enum Raised {
    Number(f64),
    Object(Gc<Payload>),
}

impl Context {
    pub(super) fn raise_record(&self, value: Raised) -> u32 {
        if self.pending.get() != 0 { return INVALID; }
        self.pending.set(match &value {
            Raised::Number(_) => THROWN_NUMBER,
            Raised::Object(_) => THROWN_OBJECT,
        });
        self.raised.set(Some(value));
        EXCEPTION
    }
}

/// # Safety
/// Follows the module contract. Numbers preserve NaNs and signed zero.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_throw_f64(raw: *mut Context, value: f64) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    ctx.raise_record(Raised::Number(value))
}

/// # Safety
/// The slot is writable. An unrelated fault stays pending for the caller.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_catch_f64(raw: *mut Context, out: *mut f64) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || ctx.pending.get() == 0 { return INVALID; }
    if ctx.pending.get() != THROWN_NUMBER { return EXCEPTION; }
    let Some(Raised::Number(value)) = ctx.raised.take() else { return INVALID };
    ctx.pending.set(0);
    out.write_unaligned(value);
    OK
}

/// # Safety
/// A live borrow becomes a counted exception root. The caller retains its
/// original owner and can release it on the exceptional edge.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_throw_ref(raw: *mut Context, handle: Handle) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !ctx.owns(handle) { return INVALID; }
    Gc::increment_strong_count(handle);
    ctx.raise_record(Raised::Object(Gc::from_raw(handle)))
}

/// # Safety
/// The output slot is empty. Success transfers the pending count to it.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_catch_ref(raw: *mut Context, out: *mut Handle) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || ctx.pending.get() == 0 || ctx.owners.get() == u32::MAX { return INVALID; }
    if ctx.pending.get() != THROWN_OBJECT { return EXCEPTION; }
    let Some(Raised::Object(value)) = ctx.raised.take() else { return INVALID };
    ctx.pending.set(0);
    ctx.publish(value, out);
    OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handlers_take_the_pending_value_before_rethrow_or_replacement() {
        unsafe {
            let raw = lumen_v1_context_new(1, 1);
            let mut out = 42.0;
            let mut object = ptr::null();
            assert_eq!(lumen_v1_catch_f64(raw, &mut out), INVALID);
            assert_eq!(lumen_v1_throw_f64(raw, -0.0), EXCEPTION);
            assert_eq!(lumen_v1_throw_f64(raw, 7.0), INVALID);
            assert_eq!(lumen_v1_catch_ref(raw, &mut object), EXCEPTION);
            assert!(object.is_null());
            assert_eq!(lumen_v1_catch_f64(raw, ptr::null_mut()), INVALID);
            assert_eq!(out, 42.0);
            assert_eq!(lumen_v1_poll(raw), OK);
            assert_eq!(lumen_v1_catch_f64(raw, &mut out), OK);
            assert_eq!(out.to_bits(), (-0.0_f64).to_bits());
            let payload = f64::from_bits(0xfff8_0000_0000_0012);
            assert_eq!(lumen_v1_throw_f64(raw, payload), EXCEPTION);
            assert_eq!(lumen_v1_catch_f64(raw, &mut out), OK);
            assert_eq!(out.to_bits(), payload.to_bits());
            assert_eq!(lumen_v1_take_error(raw), 0);
            assert_eq!(lumen_v1_throw_f64(raw, out), EXCEPTION);
            assert_eq!(lumen_v1_take_error(raw), THROWN_NUMBER);
            assert_eq!(lumen_v1_context_close(raw), OK);
        }
    }

    #[cfg(feature = "aot-record")]
    #[test]
    fn exception_owns_a_cycle_until_caught_or_discarded() {
        unsafe {
            let shape = Shape::new(1, 1, 1).unwrap().word();
            for discard in 0..3 {
                let raw = lumen_v1_context_new(1, 1);
                let mut h = ptr::null();
                assert_eq!(lumen_v1_record_new(raw, shape, &mut h), OK);
                assert_eq!(lumen_v1_record_set_ref(raw, h, shape, 0, h), OK);
                assert_eq!(lumen_v1_throw_ref(raw, h), EXCEPTION);
                lumen_v1_release(raw, h);
                assert_eq!(lumen_v1_poll(raw), OK);
                assert_eq!((*raw).heap.live_objects(), 1);
                let mut n = 91.0;
                assert_eq!(lumen_v1_catch_f64(raw, &mut n), EXCEPTION);
                assert_eq!(n, 91.0);
                if discard == 0 {
                    let mut e = ptr::null();
                    assert_eq!(lumen_v1_catch_ref(raw, &mut e), OK);
                    assert_eq!(e, h);
                    assert_eq!(lumen_v1_context_close(raw), LIVE);
                    lumen_v1_release(raw, e);
                } else if discard == 1 {
                    assert_eq!(lumen_v1_take_error(raw), THROWN_OBJECT);
                }
                assert_eq!(lumen_v1_context_close(raw), OK);
            }
        }
    }

    #[cfg(feature = "aot-record")]
    #[test]
    fn allocation_refusal_preserves_first_fault_without_allocating_again() {
        unsafe {
            let raw = lumen_v1_context_new(1, 1);
            let shape = Shape::new(1, 0, 0).unwrap().word();
            let (mut h, mut missing) = (ptr::null(), ptr::null());
            assert_eq!(lumen_v1_record_new(raw, shape, &mut h), OK);
            assert_eq!(lumen_v1_record_new(raw, shape, &mut missing), RESOURCE);
            assert_eq!(lumen_v1_throw_ref(raw, h), INVALID);
            assert_eq!(lumen_v1_take_error(raw), ALLOCATION);
            assert!(missing.is_null());
            lumen_v1_release(raw, h);
            assert_eq!(lumen_v1_context_close(raw), OK);
        }
    }
}
