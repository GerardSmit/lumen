//! Bounded ordered tables. Interned keys and binary64 keys use distinct
//! handle kinds and the same reservation, replacement and lookup machinery.
use super::*;
use crate::table::{ordered_map::LINEAR_MAX, OrderedMap};
use core::{mem::{align_of, size_of}, ptr::NonNull};

type Entries<K> = OrderedMap<K, f64>;

trait Key: Copy + Eq + Into<u64> {
    fn wrap(map: Map<Self>) -> Kind;
    fn entries(kind: &Kind) -> Option<NonNull<Entries<Self>>>;
}

macro_rules! key {
    ($ty:ty, $variant:ident) => {
        const _: () = assert!(size_of::<Entries<$ty>>() <= inline::MAX_BYTES && align_of::<Entries<$ty>>() <= 8);
        impl Key for $ty {
            fn wrap(map: Map<Self>) -> Kind { Kind::$variant(map) }
            fn entries(kind: &Kind) -> Option<NonNull<Entries<Self>>> {
                if let Kind::$variant(map) = kind { Some(map.0) } else { None }
            }
        }
    };
}

key!(u32, Map);
#[cfg(feature = "aot-number-map")]
key!(u64, NumberMap);

// The map header lives in the VM tail. Only selected map objects carry it.
// The entries are reserved once on construction, before publishing a handle.
pub(super) struct Map<K>(NonNull<Entries<K>>);

impl<K> Drop for Map<K> {
    fn drop(&mut self) {
        // SAFETY: the header is initialized before publication and this
        // is the only owning pointer. The enclosing slot is still live.
        unsafe { self.0.drop_in_place(); }
    }
}

unsafe fn allocate<K: Key>(raw: *mut Context, capacity: u32, out: *mut Handle) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if capacity as usize > LINEAR_MAX { return ctx.fail(RESOURCE, ALLOCATION); }
    ctx.construct(capacity, size_of::<Entries<K>>(), out, |h| {
        let map = Entries::<K>::try_linear(capacity as usize).ok_or_else(|| ctx.fail(RESOURCE, ALLOCATION))?;
        let p = inline::storage(h).cast::<Entries<K>>();
        p.write(map);
        Ok(K::wrap(Map(NonNull::new_unchecked(p))))
    })
}

unsafe fn query<K: Key, T>(
    raw: *mut Context, handle: Handle, out: *mut T,
    select: impl FnOnce(&Entries<K>) -> Option<T>,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || !ctx.owns(handle) { return INVALID; }
    let item = (*handle).borrow();
    let Some(entries) = K::entries(&item.kind) else { return ctx.fail(EXCEPTION, TYPE) };
    // SAFETY: the matching kind owns a live header and the item remains
    // borrowed until the callback has copied the selected value.
    match select(entries.as_ref()) {
        Some(value) => { out.write_unaligned(value); OK }
        None => ctx.fail(EXCEPTION, MISSING),
    }
}

unsafe fn get<K: Key>(raw: *mut Context, handle: Handle, key: K, out: *mut f64) -> u32 {
    query::<K, _>(raw, handle, out, |entries| {
        entries.find_entry(key.into(), |k| *k == key).map(|entry| entry.val)
    })
}

unsafe fn set<K: Key>(raw: *mut Context, handle: Handle, key: K, value: f64) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !ctx.owns(handle) { return INVALID; }
    let item = (*handle).borrow_mut();
    let capacity = item.length as usize;
    let Some(mut map) = K::entries(&item.kind) else { return ctx.fail(EXCEPTION, TYPE) };
    // SAFETY: the exclusive borrow of the owner covers this update. No
    // callbacks, allocation or safepoints occur during the mutation.
    let entries = map.as_mut();
    match entries.find_or_vacant(key.into(), |k| *k == key) {
        Ok(pos) => {
            let Some(slot) = entries.val_mut(pos) else { return INVALID };
            *slot = value;
        }
        Err(_) if entries.slots() >= capacity => return ctx.fail(RESOURCE, ALLOCATION),
        Err(hole) => { entries.insert_vacant(hole, key.into(), key, value); }
    }
    OK
}

/// # Safety
/// Follows the module contract. A failed reservation publishes no handle.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_map_new(raw: *mut Context, capacity: u32, out: *mut Handle) -> u32 {
    allocate::<u32>(raw, capacity, out)
}

/// # Safety
/// Borrow a live table and a separate writable double.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_map_get(
    raw: *mut Context, handle: Handle, key: u32, out: *mut f64,
) -> u32 {
    get(raw, handle, key, out)
}

/// # Safety
/// No borrow may alias this table during mutation. Replacing an existing
/// value preserves its original iteration position, even at capacity.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_map_set(
    raw: *mut Context, handle: Handle, key: u32, value: f64,
) -> u32 {
    set(raw, handle, key, value)
}

/// # Safety
/// Borrow a live table. Both outputs are distinct and writable on success.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_map_entry(
    raw: *mut Context, handle: Handle, index: u32, key: *mut u32, value: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if key.is_null() || value.is_null() || !ctx.owns(handle) { return INVALID; }
    let item = (*handle).borrow();
    let Kind::Map(map) = &item.kind else { return ctx.fail(EXCEPTION, TYPE) };
    let Some(entry) = map.0.as_ref().get(index as usize) else { return ctx.fail(EXCEPTION, BOUNDS) };
    key.write_unaligned(entry.key);
    value.write_unaligned(entry.val);
    OK
}

#[cfg(feature = "aot-number-map")]
pub use numbers::*;

#[cfg(feature = "aot-number-map")]
mod numbers {
    use super::*;
    use crate::value::number_key;

    /// # Safety
    /// The caller lends a context and separate, empty handle storage.
    #[no_mangle]
    pub unsafe extern "C" fn lumen_v1_number_map_new(raw: *mut Context, capacity: u32, out: *mut Handle) -> u32 {
        allocate::<u64>(raw, capacity, out)
    }

    /// # Safety
    /// Borrow the table and separate result storage. Absence preserves the output.
    #[no_mangle]
    pub unsafe extern "C" fn lumen_v1_number_map_get(
        raw: *mut Context, handle: Handle, key: f64, out: *mut f64,
    ) -> u32 {
        get(raw, handle, number_key(key), out)
    }

    /// # Safety
    /// Borrow the table exclusively during the update. Only the key is canonicalized.
    #[no_mangle]
    pub unsafe extern "C" fn lumen_v1_number_map_set(
        raw: *mut Context, handle: Handle, key: f64, value: f64,
    ) -> u32 {
        set(raw, handle, number_key(key), value)
    }

    /// # Safety
    /// Borrow the table and separate result storage. Absence returns zero.
    #[no_mangle]
    pub unsafe extern "C" fn lumen_v1_number_map_has(
        raw: *mut Context, handle: Handle, key: f64, out: *mut u32,
    ) -> u32 {
        let key = number_key(key);
        query::<u64, _>(raw, handle, out, |entries| {
            Some(u32::from(entries.find_entry(key, |k| *k == key).is_some()))
        })
    }

    /// # Safety
    /// Borrow the table and separate result storage.
    #[no_mangle]
    pub unsafe extern "C" fn lumen_v1_number_map_len(raw: *mut Context, handle: Handle, out: *mut u32) -> u32 {
        query::<u64, _>(raw, handle, out, |entries| Some(entries.len() as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_table_preserves_replacement_order_and_reports_absence() {
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            let mut h = ptr::null();
            assert_eq!(lumen_v1_map_new(ctx, LINEAR_MAX as u32 + 1, &mut h), RESOURCE);
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            assert!(h.is_null());
            assert_eq!(lumen_v1_map_new(ctx, 2, &mut h), OK);
            for (key, val) in [(7, 1.), (2, 2.), (7, 3.)] {
                assert_eq!(lumen_v1_map_set(ctx, h, key, val), OK);
                assert_eq!(lumen_v1_poll(ctx), OK);
            }
            assert_eq!(lumen_v1_map_set(ctx, h, 5, 6.), RESOURCE);
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            let (mut k, mut v) = (0, 0.);
            assert_eq!(lumen_v1_map_get(ctx, h, 7, &mut v), OK);
            assert_eq!(v, 3.);
            assert_eq!(lumen_v1_map_get(ctx, h, 5, &mut v), EXCEPTION);
            assert_eq!(lumen_v1_take_error(ctx), MISSING);
            assert_eq!(v, 3.);
            assert_eq!(lumen_v1_map_entry(ctx, h, 0, &mut k, &mut v), OK);
            assert_eq!((k, v), (7, 3.));
            assert_eq!(lumen_v1_map_entry(ctx, h, 1, &mut k, &mut v), OK);
            assert_eq!((k, v), (2, 2.));
            assert_eq!(lumen_v1_map_entry(ctx, h, 2, &mut k, &mut v), EXCEPTION);
            assert_eq!((k, v), (2, 2.));
            assert_eq!(lumen_v1_take_error(ctx), BOUNDS);
            lumen_v1_release(ctx, h);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[cfg(feature = "aot-number-map")]
    #[test]
    fn number_keys_share_zero_and_nan_but_preserve_values_and_handle_types() {
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            let mut h = ptr::null();
            assert_eq!(lumen_v1_number_map_new(ctx, 2, &mut h), OK);
            let nan = f64::from_bits(0xfff0_0000_0000_4321);
            for (key, value) in [(-0.0, 3.0), (nan, 4.0), (0.0, -0.0), (f64::NAN, 9.0)] {
                assert_eq!(lumen_v1_number_map_set(ctx, h, key, value), OK);
                assert_eq!(lumen_v1_poll(ctx), OK);
            }
            let (mut value, mut count) = (0.0, 0);
            assert_eq!(lumen_v1_number_map_len(ctx, h, &mut count), OK);
            assert_eq!(count, 2);
            assert_eq!(lumen_v1_number_map_get(ctx, h, -0.0, &mut value), OK);
            assert_eq!(value.to_bits(), (-0.0_f64).to_bits());
            assert_eq!(lumen_v1_number_map_get(ctx, h, nan, &mut value), OK);
            assert_eq!(value, 9.0);
            for (key, expected) in [(0.0, 1), (nan, 1), (1.0, 0), (f64::INFINITY, 0)] {
                assert_eq!(lumen_v1_number_map_has(ctx, h, key, &mut count), OK);
                assert_eq!(count, expected);
            }
            assert_eq!(lumen_v1_number_map_set(ctx, h, 5.0, 42.0), RESOURCE);
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            assert_eq!(lumen_v1_number_map_get(ctx, h, 5.0, &mut value), EXCEPTION);
            assert_eq!(lumen_v1_take_error(ctx), MISSING);
            assert_eq!(lumen_v1_map_get(ctx, h, 0, &mut value), EXCEPTION);
            assert_eq!(lumen_v1_take_error(ctx), TYPE);
            assert_eq!(value, 9.0);
            lumen_v1_release(ctx, h);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }
}
