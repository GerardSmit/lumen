//! Containers every language's objects are built from:
//!
//! - [`OrderedMap`]: insertion-ordered compact hash map (entries + SwissTable-style index,
//!   tombstones, linear scan for small maps), with the hash supplied by the caller and key equality
//!   answered by a caller callback that may ask for a slow comparison (Python's `__eq__`).
//!   Python's dict and Luau's table hash part.
//! - [`Shapes`](shapes::ShapeTable) / [`Shape`]: hidden-class transition tree, generic over the
//!   key type through [`ShapeKeys`]. JS property maps.
//! - [`Names`]: one string object per name, so that caches may compare names by identity.
//! - [`EntryVec`]: a 16-byte thin vector with inline / shared / owned storage modes.
//! - [`PackedVec`] and the dense element sidecar ([`DenseStorage`], [`DenseBuffers`],
//!   [`Classic`]): packed slots with holes, or a slot map plus a raw-f64 numeric mirror, generic
//!   over the slot type through [`DenseSlot`].
//!
//! See `docs/lumen-vm.md`.

#[cfg(feature = "hosted")]
pub mod dense;
#[cfg(feature = "hosted")]
pub mod entry_vec;
#[cfg(feature = "hosted")]
pub mod names;
pub mod ordered_map;
#[cfg(feature = "hosted")]
pub mod packed_vec;
pub mod record;
#[cfg(feature = "hosted")]
pub mod shapes;

#[cfg(feature = "hosted")]
pub use dense::{
    Classic, DENSE_BOXED, DenseBuffers, DenseStorage, MIRROR_ALL_I32, MIRROR_DEFAULT,
    MIRROR_HOLE, MIRROR_NO_HOLES, MIRROR_OK, NO_SLOT, f64_exact_i32,
};
#[cfg(feature = "hosted")]
pub use entry_vec::EntryVec;
#[cfg(feature = "hosted")]
pub use names::{Name, Names};
pub use ordered_map::{Entry, KeyEq, Lookup, OrderedMap, Vacant};
#[cfg(feature = "hosted")]
pub use packed_vec::{DenseSlot, PackedVec};
pub use record::RecordCache;
#[cfg(feature = "hosted")]
pub use shapes::{Shape, ShapeKeys, ShapeTable, ShapeTableCensus};

/// Append a run of slots whose bitwise copies are independent values.
///
/// # Safety
/// What the slots in `run` own must have been counted once more, so that a copy of the bits is a clone.
#[cfg(feature = "aot-dynamic")]
#[inline]
pub(crate) unsafe fn append_flat<T>(to: &mut alloc::vec::Vec<T>, run: &[T]) {
    let start = to.len();
    assert!(run.len() <= to.capacity() - start);
    // SAFETY: the reserved tail is disjoint from the borrowed run. All copies
    // are initialized before the vector takes ownership of them.
    unsafe {
        core::ptr::copy_nonoverlapping(run.as_ptr(), to.as_mut_ptr().add(start), run.len());
        to.set_len(start + run.len());
    }
}
