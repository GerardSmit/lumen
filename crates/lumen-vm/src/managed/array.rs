//! Fixed-length, zero-initialized binary64 vectors. Handles remain opaque.
//! The caller owns a strong count during every synchronous borrow.
use super::*;
use core::mem::size_of;

impl Context {
    unsafe fn vector_length(&self, handle: Handle) -> Result<u32, u32> {
        if !self.owns(handle) { return Err(INVALID); }
        let item = (*handle).borrow();
        if !matches!(item.kind, Kind::Vector) {
            return Err(self.fail(EXCEPTION, TYPE));
        }
        Ok(item.length)
    }

    unsafe fn index(&self, handle: Handle, policy: u32, index: u32) -> Result<u32, u32> {
        position(policy, index, self.vector_length(handle)?).ok_or_else(|| self.fail(EXCEPTION, BOUNDS))
    }

    unsafe fn element(&self, handle: Handle, index: u32) -> Result<*mut f64, u32> {
        let index = self.index(handle, ZERO_BASED, index)?;
        // SAFETY: allocation checked the product. The object cannot move
        // and the caller performs no poll between this check and the access.
        Ok(inline::storage(handle).cast::<f64>().add(index as usize))
    }
}

/// # Safety
/// Borrow a live vector and a separate writable result. The signed index
/// is passed as raw i32 bits to preserve the same ABI on all targets.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_array_index(
    raw: *mut Context, handle: Handle, policy: u32, index: u32, out: *mut u32,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || policy > ONE_BASED { return INVALID; }
    match ctx.index(handle, policy, index) {
        Ok(pos) => { out.write_unaligned(pos); OK }
        Err(status) => status,
    }
}

/// # Safety
/// See the managed module contract. No writes on failure, including when
/// the requested size exceeds the selected inline profile.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_array_new_f64(raw: *mut Context, length: u32, out: *mut Handle) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || ctx.owners.get() == u32::MAX { return INVALID; }
    let Some(bytes) = (length as usize).checked_mul(size_of::<f64>()) else {
        return ctx.fail(RESOURCE, ALLOCATION);
    };
    ctx.construct(length, bytes, out, |_| Ok(Kind::Vector))
}

/// # Safety
/// The caller lends a live handle and a writable double. Some 32-bit ABIs
/// guarantee only four-byte alignment for the output.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_array_get_f64(
    raw: *mut Context, handle: Handle, index: u32, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    match ctx.element(handle, index) {
        Ok(element) => {
            out.write_unaligned(element.read());
            #[cfg(feature = "aot-observe")]
            ctx.record(|m| m.reads = m.reads.saturating_add(1));
            OK
        }
        Err(status) => status,
    }
}

/// # Safety
/// The handle is borrowed for this call and has a live external owner.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_array_set_f64(
    raw: *mut Context, handle: Handle, index: u32, value: f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    match ctx.element(handle, index) {
        Ok(element) => {
            element.write(value);
            #[cfg(feature = "aot-observe")]
            ctx.record(|m| m.writes = m.writes.saturating_add(1));
            OK
        }
        Err(status) => status,
    }
}

/// Add a live prefix in enumeration order, starting at positive zero.
/// Keep reassociation off. Spare capacity is never part of the sequence.
///
/// # Safety
/// The caller lends a live vector and a separate writable result. There
/// are no callbacks, allocations or collection points in this borrow.
#[cfg(feature = "aot-array-sum")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_array_sum_f64(
    raw: *mut Context, handle: Handle, count: u32, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    match ctx.vector_length(handle) {
        Err(status) => return status,
        Ok(length) if count > length => return ctx.fail(EXCEPTION, BOUNDS),
        Ok(_) => {}
    }
    let mut total = 0.0;
    if count != 0 {
        // SAFETY: vector_length validated the owner, kind and bound.
        let data = inline::storage(handle).cast::<f64>();
        for i in 0..count as usize { total += data.add(i).read(); }
    }
    out.write_unaligned(total);
    #[cfg(feature = "aot-observe")]
    ctx.record(|m| m.reads = m.reads.saturating_add(count));
    OK
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "aot-array-sum")]
    #[test]
    fn sum_observes_only_a_valid_prefix_in_order() {
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            let mut array = ptr::null();
            assert_eq!(lumen_v1_array_new_f64(ctx, 5, &mut array), OK);
            let mut v = -7.0;
            assert_eq!(lumen_v1_array_sum_f64(ctx, array, 0, &mut v), OK);
            assert_eq!(v.to_bits(), 0);
            for (i, n) in [1.0e20, 2.0, -1.0e20, 3.0, f64::NAN].into_iter().enumerate() {
                assert_eq!(lumen_v1_array_set_f64(ctx, array, i as u32, n), OK);
            }
            assert_eq!(lumen_v1_poll(ctx), OK);
            assert_eq!(lumen_v1_array_sum_f64(ctx, array, 4, &mut v), OK);
            assert_eq!(v, 3.0);
            assert_eq!(lumen_v1_array_sum_f64(ctx, array, 6, &mut v), EXCEPTION);
            assert_eq!(lumen_v1_take_error(ctx), BOUNDS);
            assert_eq!(v, 3.0);
            assert_eq!(lumen_v1_array_sum_f64(ctx, array, 5, &mut v), OK);
            assert!(v.is_nan());
            lumen_v1_release(ctx, array);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[test]
    fn zero_length_exhaustion_and_cleanup() {
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            assert!(!ctx.is_null());
            let mut array = ptr::null();
            assert_eq!(lumen_v1_array_new_f64(ctx, 0, &mut array), OK);
            let mut value = -1.;
            assert_eq!(lumen_v1_array_get_f64(ctx, array, 0, &mut value), EXCEPTION);
            assert_eq!(value, -1.);
            assert_eq!(lumen_v1_context_close(ctx), LIVE);
            let mut other = ptr::null();
            assert_eq!(lumen_v1_array_new_f64(ctx, 1, &mut other), RESOURCE);
            assert!(other.is_null());
            lumen_v1_release(ctx, array);
            assert_eq!(lumen_v1_take_error(ctx), BOUNDS);
            assert_eq!(lumen_v1_array_new_f64(ctx, u32::MAX, &mut other), RESOURCE);
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            assert_eq!(lumen_v1_poll(ctx), OK);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[test]
    fn roots_survive_collection_but_cannot_cross_heaps() {
        unsafe {
            let a = lumen_v1_context_new(2, 1);
            let b = lumen_v1_context_new(2, 1);
            let mut h = ptr::null();
            assert_eq!(lumen_v1_array_new_f64(a, 2, &mut h), OK);
            let mut alias = ptr::null();
            assert_eq!(lumen_v1_retain(a, h, &mut alias), OK);
            assert_eq!(lumen_v1_array_set_f64(a, h, 0, -0.0), OK);
            assert_eq!(lumen_v1_array_set_f64(b, h, 0, 7.), INVALID);
            lumen_v1_release(a, h);
            assert_eq!(lumen_v1_poll(a), OK);
            let mut value = 0.;
            assert_eq!(lumen_v1_array_get_f64(a, alias, 0, &mut value), OK);
            assert_eq!(value.to_bits(), (-0.0_f64).to_bits());
            assert_eq!(lumen_v1_array_get_f64(a, alias, 1, &mut value), OK);
            assert_eq!(value.to_bits(), 0);
            lumen_v1_release(a, alias);
            assert_eq!(lumen_v1_context_close(a), OK);
            assert_eq!(lumen_v1_context_close(b), OK);
        }
    }
}
