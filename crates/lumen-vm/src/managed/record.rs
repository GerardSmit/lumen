//! Sealed layouts share the VM slot with their fields. A reference slot
//! contains exactly one strong count or a null, including during construction.
use super::*;
use core::{mem::{align_of, size_of}, ptr::NonNull};

#[repr(C)]
union Slot {
    number: f64,
    owner: Handle,
}

const _: () = assert!(size_of::<Slot>() == 8 && align_of::<Slot>() <= 8);

pub(super) struct Fields {
    shape: Shape,
    // Preserve the provenance of the full slab allocation. A pointer
    // narrowed to &Payload cannot be used to address the tail.
    base: NonNull<Slot>,
}

impl Fields {
    pub(super) unsafe fn new(shape: Shape, handle: Handle) -> Self {
        let base = if shape.count() == 0 {
            NonNull::dangling()
        } else {
            NonNull::new_unchecked(inline::storage(handle).cast::<Slot>())
        };
        for i in 0..shape.count() {
            let slot = if shape.reference(i) {
                Slot { owner: ptr::null() }
            } else {
                Slot { number: 0.0 }
            };
            base.as_ptr().add(i).write(slot);
        }
        Self { shape, base }
    }

    #[cfg(feature = "aot-call")]
    pub(super) fn shape(&self) -> u32 { self.shape.word() }

    /// The caller checks the reference bitmap. Acquire the new edge before
    /// dropping the old one, even when both refer to the same box.
    unsafe fn replace(slot: *mut Slot, child: Handle) {
        if !child.is_null() { Gc::increment_strong_count(child); }
        let old = ptr::replace(ptr::addr_of_mut!((*slot).owner), child);
        if !old.is_null() { Gc::decrement_strong_count(old); }
    }

    #[cfg(feature = "aot-call")]
    pub(super) unsafe fn capture(handle: Handle, environment: Handle) -> Self {
        let fields = Self::new(Shape::new(1, 1, 1).unwrap(), handle);
        Self::replace(fields.base.as_ptr(), environment);
        fields
    }

    #[cfg(feature = "aot-call")]
    pub(super) unsafe fn environment(&self) -> Handle {
        (*self.base.as_ptr()).owner
    }

    pub(super) fn trace<V: Visitor<Payload>>(
        &self, from: usize, limit: usize, visitor: &mut V,
    ) -> Option<usize> {
        let end = from.saturating_add(limit).min(self.shape.count());
        for i in from..end {
            if self.shape.reference(i) {
                // SAFETY: the shape never changes and each non-null slot
                // owns the target through this visit, even for a self edge.
                if let Some(target) = unsafe { (*self.base.as_ptr().add(i)).owner.as_ref() } {
                    visitor.strong(target);
                }
            }
        }
        (end < self.shape.count()).then_some(end)
    }
}

impl Drop for Fields {
    fn drop(&mut self) {
        for i in 0..self.shape.count() {
            if self.shape.reference(i) {
                // SAFETY: a cycle sweep holds every victim until clear has
                // finished, and normal teardown has exclusive slot access.
                unsafe {
                    let owner = (*self.base.as_ptr().add(i)).owner;
                    if !owner.is_null() { Gc::decrement_strong_count(owner); }
                }
            }
        }
    }
}

impl Context {
    unsafe fn record_field(
        &self, handle: Handle, word: u32, index: u32, reference: bool,
    ) -> Result<*mut Slot, u32> {
        if !self.owns(handle) { return Err(INVALID); }
        let payload = (*handle).borrow();
        let Kind::Record(fields) = &payload.kind else { return Err(self.fail(EXCEPTION, TYPE)) };
        let i = index as usize;
        if fields.shape.word() != word { return Err(self.fail(EXCEPTION, TYPE)); }
        if i >= fields.shape.count() { return Err(self.fail(EXCEPTION, BOUNDS)); }
        if fields.shape.reference(i) != reference { return Err(self.fail(EXCEPTION, TYPE)); }
        // The borrowed parent remains externally rooted for the call.
        Ok(fields.base.as_ptr().add(i))
    }
}

#[cfg(feature = "aot-resume")]
pub(super) const MAX_BYTES: usize = Shape::MAX_FIELDS * size_of::<Slot>();

/// # Safety
/// Follows the module contract. A malformed descriptor creates no object.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_record_new(raw: *mut Context, word: u32, out: *mut Handle) -> u32 {
    allocate(raw, word, out, 0)
}

/// Reserve a larger tail only when a caller deliberately groups several
/// kinds of object into one slab class. The visible shape is unchanged.
pub(super) unsafe fn allocate(raw: *mut Context, word: u32, out: *mut Handle, minimum: usize) -> u32 {
    let (Some(ctx), Some(shape)) = (raw.as_ref(), Shape::decode(word)) else { return INVALID };
    let bytes = (shape.count() * size_of::<Slot>()).max(minimum);
    ctx.construct(shape.count() as u32, bytes, out, |h| Ok(Kind::Record(Fields::new(shape, h))))
}

/// # Safety
/// The output is writable and the parent remains rooted until return.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_record_get_f64(
    raw: *mut Context, handle: Handle, word: u32, index: u32, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    match ctx.record_field(handle, word, index, false) {
        Ok(slot) => { out.write_unaligned((*slot).number); OK }
        Err(status) => status,
    }
}

/// # Safety
/// Follows the module contract. No pending borrow may alias this slot.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_record_set_f64(
    raw: *mut Context, handle: Handle, word: u32, index: u32, value: f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    match ctx.record_field(handle, word, index, false) {
        Ok(slot) => { (*slot).number = value; OK }
        Err(status) => status,
    }
}

/// # Safety
/// On success a non-null result has one owner. Null owns nothing.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_record_get_ref(
    raw: *mut Context, handle: Handle, word: u32, index: u32, out: *mut Handle,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    match ctx.record_field(handle, word, index, true) {
        Ok(slot) => {
            let owner = (*slot).owner;
            if owner.is_null() { out.write_unaligned(ptr::null()); OK }
            else { lumen_v1_retain(raw, owner, out) }
        }
        Err(status) => status,
    }
}

/// # Safety
/// Parent and non-null child are live borrows from the same context. The
/// new edge owns its count before the old count can run a destructor.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_record_set_ref(
    raw: *mut Context, handle: Handle, word: u32, index: u32, child: Handle,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !child.is_null() && !ctx.owns(child) { return INVALID; }
    let slot = match ctx.record_field(handle, word, index, true) {
        Ok(slot) => slot,
        Err(status) => return status,
    };
    Fields::replace(slot, child);
    OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_checked_before_writes_and_edges_do_not_cross_heaps() {
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            let other = lumen_v1_context_new(1, 1);
            let (mut a, mut b) = (ptr::null(), ptr::null());
            let w = Shape::new(1, 2, 2).unwrap().word();
            assert_eq!(lumen_v1_record_new(ctx, 0, &mut a), INVALID);
            assert!(a.is_null());
            assert_eq!(lumen_v1_record_new(ctx, w, &mut a), OK);
            assert_eq!(lumen_v1_record_new(ctx, w, &mut b), RESOURCE);
            assert!(b.is_null());
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            assert_eq!(lumen_v1_record_new(other, w, &mut b), OK);
            assert_eq!(lumen_v1_record_set_ref(ctx, a, w, 1, b), INVALID);
            assert_eq!(lumen_v1_record_set_f64(ctx, a, w, 0, -0.0), OK);
            for (bad, i) in [(w ^ 1, 0), (w + (1 << 21), 0), (w, 1)] {
                assert_eq!(lumen_v1_record_set_f64(ctx, a, bad, i, 9.0), EXCEPTION);
                assert_eq!(lumen_v1_take_error(ctx), TYPE);
            }
            let mut n = 7.0;
            assert_eq!(lumen_v1_record_get_f64(ctx, a, w, 2, &mut n), EXCEPTION);
            assert_eq!(n, 7.0);
            assert_eq!(lumen_v1_take_error(ctx), BOUNDS);
            assert_eq!(lumen_v1_record_get_f64(ctx, a, w, 0, &mut n), OK);
            assert_eq!(n.to_bits(), (-0.0_f64).to_bits());
            let mut empty = ptr::null();
            assert_eq!(lumen_v1_record_get_ref(ctx, a, w, 1, &mut empty), OK);
            assert!(empty.is_null());
            lumen_v1_release(other, b);
            lumen_v1_release(ctx, a);
            assert_eq!(lumen_v1_context_close(other), OK);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[test]
    fn a_record_cannot_grow_past_the_hosts_slab_even_with_dynamic_tables() {
        unsafe {
            let ctx = lumen_v1_context_new(8, 1);
            let small = Shape::new(1, 1, 1).unwrap().word();
            let large = Shape::new(2, 3, 0).unwrap().word();
            let (mut a, mut b) = (ptr::null(), ptr::null());
            assert_eq!(lumen_v1_record_new(ctx, small, &mut a), OK);
            assert_eq!(lumen_v1_record_set_ref(ctx, a, small, 0, a), OK);
            // The other slot class needs a new chunk, but the live record owns the only one.
            assert_eq!(lumen_v1_record_new(ctx, large, &mut b), RESOURCE);
            assert!(b.is_null());
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            lumen_v1_release(ctx, a);
            assert_eq!((*ctx).heap.live_objects(), 1);
            assert_eq!(lumen_v1_record_new(ctx, large, &mut b), OK);
            assert_eq!((*ctx).heap.chunk_count(), 1);
            assert_eq!(lumen_v1_take_error(ctx), OK);
            lumen_v1_release(ctx, b);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[test]
    fn same_edge_self_edge_and_mutual_cycle_survive_only_while_rooted() {
        unsafe {
            let ctx = lumen_v1_context_new(2, 1);
            let w = Shape::new(17, 3, 5).unwrap().word();
            for _ in 0..24 {
                let (mut a, mut b) = (ptr::null(), ptr::null());
                assert_eq!(lumen_v1_record_new(ctx, w, &mut a), OK);
                assert_eq!(lumen_v1_record_new(ctx, w, &mut b), OK);
                assert_eq!(lumen_v1_record_set_f64(ctx, b, w, 1, 42.), OK);
                for edge in [a, b, b] {
                    assert_eq!(lumen_v1_record_set_ref(ctx, a, w, 0, edge), OK);
                    assert_eq!(lumen_v1_poll(ctx), OK);
                }
                assert_eq!(lumen_v1_record_set_ref(ctx, a, w, 2, a), OK);
                assert_eq!(lumen_v1_record_set_ref(ctx, b, w, 0, a), OK);
                lumen_v1_release(ctx, b);
                assert_eq!(lumen_v1_poll(ctx), OK);
                let mut alias = ptr::null();
                assert_eq!(lumen_v1_record_get_ref(ctx, a, w, 0, &mut alias), OK);
                assert_eq!(alias, b);
                lumen_v1_release(ctx, a);
                assert_eq!(lumen_v1_poll(ctx), OK);
                let mut n = -1.;
                assert_eq!(lumen_v1_record_get_f64(ctx, alias, w, 1, &mut n), OK);
                assert_eq!(n, 42.);
                lumen_v1_release(ctx, alias);
                assert_eq!((*ctx).heap.live_objects(), 2);
                assert_eq!(lumen_v1_poll(ctx), OK);
                assert_eq!((*ctx).heap.live_objects(), 0);
            }
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }
}
