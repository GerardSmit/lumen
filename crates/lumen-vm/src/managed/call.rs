//! A bound function owns its environment through a normal counted field.
//! A method call borrows an already rooted receiver. No heap borrow survives
//! a transition to generated code, which may allocate or collect.
use super::*;

pub type Entry = unsafe extern "C" fn(*mut Context, Handle, f64, f64, *mut f64) -> u32;

/// One sealed dispatch row. Rows and code are native, immutable and local
/// to the loaded image. A package must resolve them before publication.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Method {
    pub shape: u32,
    pub slot: u32,
    pub signature: u32,
    pub entry: Option<Entry>,
}

fn valid(signature: u32) -> bool {
    call_signature((signature & 0xff) as usize) == Some(signature)
}

unsafe fn enter(
    raw: *mut Context, receiver: Handle, entry: Entry, x: f64, y: f64, out: *mut f64,
) -> u32 {
    let ctx = &*raw;
    if out.is_null() || ctx.pending.get() != 0 { return INVALID; }
    let mut result = 0.0;
    let status = ctx.with_depth(|| entry(raw, receiver, x, y, &mut result));
    if status == OK {
        if ctx.pending.get() != 0 { return INVALID; }
        out.write_unaligned(result);
    }
    status
}

/// # Safety
/// The environment is either a borrowed handle or null. Code must remain
/// live until the last bound function has gone away. The output is empty.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_bind(
    raw: *mut Context, environment: Handle, signature: u32, entry: Option<Entry>, out: *mut Handle,
) -> u32 {
    let (Some(ctx), Some(entry)) = (raw.as_ref(), entry) else { return INVALID };
    if !valid(signature) || (!environment.is_null() && !ctx.owns(environment)) { return INVALID; }
    ctx.construct(signature, 8, out, |h| Ok(Kind::Closure {
        fields: record::Fields::capture(h, environment), entry,
    }))
}

/// # Safety
/// The caller owns the closure through the call and supplies an empty result.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_invoke(
    raw: *mut Context, handle: Handle, signature: u32, x: f64, y: f64, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !ctx.owns(handle) { return INVALID; }
    let (environment, entry) = {
        let payload = (*handle).borrow();
        let Kind::Closure { fields, entry } = &payload.kind else { return ctx.fail(EXCEPTION, TYPE) };
        if signature != payload.length { return ctx.fail(EXCEPTION, SIGNATURE); }
        (fields.environment(), *entry)
    };
    enter(raw, environment, entry, x, y, out)
}

/// # Safety
/// The caller owns the receiver and the table of count immutable rows for
/// this call. No row may outlive its image. The output is written on success.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_dispatch(
    raw: *mut Context, receiver: Handle, rows: *const Method, count: u32,
    slot: u32, signature: u32, x: f64, y: f64, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if rows.is_null() || count == 0 || count > 256 || !ctx.owns(receiver) { return INVALID; }
    let word = {
        let payload = (*receiver).borrow();
        let Kind::Record(fields) = &payload.kind else { return ctx.fail(EXCEPTION, TYPE) };
        fields.shape()
    };
    let mut method = None;
    for row in core::slice::from_raw_parts(rows, count as usize) {
        if row.shape == word && row.slot == slot {
            if method.replace(*row).is_some() { return INVALID; }
        }
    }
    let Some(row) = method else { return ctx.fail(EXCEPTION, METHOD) };
    if !valid(signature) || signature != row.signature { return ctx.fail(EXCEPTION, SIGNATURE); }
    let Some(entry) = row.entry else { return INVALID };
    enter(raw, receiver, entry, x, y, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIG: u32 = call_signature(1).unwrap();
    const SHAPE: u32 = Shape::new(73, 1, 0).unwrap().word();

    unsafe extern "C" fn add(raw: *mut Context, env: Handle, n: f64, _: f64, out: *mut f64) -> u32 {
        if lumen_v1_poll(raw) != OK { return RESOURCE; }
        let mut v = 0.0;
        let s = lumen_v1_record_get_f64(raw, env, SHAPE, 0, &mut v);
        if s != OK { return s; }
        out.write(v + n);
        lumen_v1_record_set_f64(raw, env, SHAPE, 0, v + n)
    }

    unsafe extern "C" fn fail(_: *mut Context, _: Handle, _: f64, _: f64, out: *mut f64) -> u32 {
        out.write(-1.0);
        INVALID
    }

    #[test]
    fn escaping_siblings_share_one_cell_and_survive_collection() {
        unsafe {
            let raw = lumen_v1_context_new(3, 1);
            let (mut env, mut a, mut b) = (ptr::null(), ptr::null(), ptr::null());
            assert_eq!(lumen_v1_record_new(raw, SHAPE, &mut env), OK);
            assert_eq!(lumen_v1_record_set_f64(raw, env, SHAPE, 0, 3.0), OK);
            assert_eq!(lumen_v1_bind(raw, env, SIG, Some(add), &mut a), OK);
            assert_eq!(lumen_v1_bind(raw, env, SIG, Some(add), &mut b), OK);
            lumen_v1_release(raw, env);
            let mut out = -1.0;
            assert_eq!(lumen_v1_invoke(raw, a, SIG + 1, 2.0, 0.0, &mut out), EXCEPTION);
            assert_eq!(lumen_v1_take_error(raw), SIGNATURE);
            assert_eq!(out, -1.0);
            for (fun, expected) in [(a, 5.0), (b, 7.0)] {
                assert_eq!(lumen_v1_invoke(raw, fun, SIG, 2.0, 0.0, &mut out), OK);
                assert_eq!(out, expected);
                lumen_v1_release(raw, fun);
            }
            assert_eq!(lumen_v1_context_close(raw), OK);
        }
    }

    #[test]
    fn preallocated_receiver_checks_slot_receiver_shape_and_signature_without_allocating() {
        unsafe {
            let raw = lumen_v1_context_new(1, 1);
            let mut h = ptr::null();
            assert_eq!(lumen_v1_record_new(raw, SHAPE, &mut h), OK);
            let row = Method { shape: SHAPE, slot: 2, signature: SIG, entry: Some(add) };
            let rows = [Method { shape: SHAPE + (1 << 21), entry: Some(fail), ..row }, row];
            let mut v = 4.0;
            let invoke = |table: &[Method], slot, sig, out| lumen_v1_dispatch(
                raw, h, table.as_ptr(), table.len() as u32, slot, sig, 7.0, 0.0, out,
            );
            assert_eq!(invoke(&rows, 3, SIG, &mut v), EXCEPTION);
            assert_eq!(lumen_v1_take_error(raw), METHOD);
            assert_eq!(invoke(&rows[..1], 2, SIG, &mut v), EXCEPTION);
            assert_eq!(lumen_v1_take_error(raw), METHOD);
            assert_eq!(invoke(&rows, 2, SIG + 1, &mut v), EXCEPTION);
            assert_eq!(lumen_v1_take_error(raw), SIGNATURE);
            assert_eq!(invoke(&[row, row], 2, SIG, &mut v), INVALID);
            assert_eq!(invoke(&[Method { entry: Some(fail), ..row }], 2, SIG, &mut v), INVALID);
            assert_eq!(v, 4.0);
            assert_eq!(invoke(&rows, 2, SIG, &mut v), OK);
            assert_eq!(v, 7.0);
            assert_eq!((*raw).heap.live_objects(), 1);
            lumen_v1_release(raw, h);
            assert_eq!(lumen_v1_context_close(raw), OK);
        }
    }

    #[test]
    fn closure_cycle_is_collectible_and_failed_binds_publish_nothing() {
        unsafe {
            let raw = lumen_v1_context_new(2, 1);
            let (mut env, mut f, mut extra) = (ptr::null(), ptr::null(), ptr::null());
            let w = Shape::new(3, 1, 1).unwrap().word();
            assert_eq!(lumen_v1_record_new(raw, w, &mut env), OK);
            assert_eq!(lumen_v1_bind(raw, env, 0, Some(add), &mut f), INVALID);
            assert_eq!(lumen_v1_bind(raw, env, SIG, None, &mut f), INVALID);
            assert!(f.is_null());
            assert_eq!(lumen_v1_bind(raw, env, SIG, Some(add), &mut f), OK);
            assert_eq!(lumen_v1_bind(raw, env, SIG, Some(add), &mut extra), RESOURCE);
            assert!(extra.is_null());
            assert_eq!(lumen_v1_take_error(raw), ALLOCATION);
            assert_eq!(lumen_v1_record_set_ref(raw, env, w, 0, f), OK);
            lumen_v1_release(raw, env);
            lumen_v1_release(raw, f);
            assert_eq!(lumen_v1_poll(raw), OK);
            assert_eq!((*raw).heap.live_objects(), 0);
            assert_eq!(lumen_v1_context_close(raw), OK);
        }
    }
}
