//! Inline, zero-initialized storage after an ordinary counted heap box.
//! A payload chooses this layout through GcPayload::SLOT_SIZES. Allocation,
//! release and tracing still belong to the same Heap and Gc implementations.
use super::{Gc, GcBox, GcPayload, Heap, SlabError, CHUNK_BYTES, SLOTS_OFF};
use crate::collect::compact::{Counted, Workspace};
use alloc::boxed::Box;
use core::mem::size_of;

pub const MAX_BYTES: usize = 512;

const fn offset<T: GcPayload>() -> usize {
    size_of::<GcBox<T>>().next_multiple_of(8)
}

pub const fn slots<T: GcPayload>() -> [usize; 8] {
    let n = offset::<T>();
    [size_of::<GcBox<T>>(), n+8, n+16, n+32, n+64, n+128, n+256, n+MAX_BYTES]
}

pub fn class<T: GcPayload>(bytes: usize) -> Option<usize> {
    if bytes == 0 { return Some(0); }
    let size = offset::<T>().checked_add(bytes)?;
    T::SLOT_SIZES.iter().position(|&n| n >= size && n.is_multiple_of(8))
}

/// # Safety
/// `object` must be a live pointer returned by this heap. The caller checks
/// the exact logical size and restricts accesses to that range, even if the
/// backing slot has padding. No mutable references may alias this region.
pub unsafe fn storage<T: GcPayload>(object: *const GcBox<T>) -> *mut u8 {
    // Derive from the original allocation, never a reference narrowed to
    // just the payload. Every nonempty tail starts at an eight-byte boundary.
    object.cast_mut().cast::<u8>().add(offset::<T>())
}

impl<T: GcPayload> Heap<T> {
    /// # Safety
    /// Like Heap::new, the heap must reach a stable address before use.
    /// The nightly fallible-init configuration additionally reports failure
    /// of the small reference counted control allocations at startup.
    pub unsafe fn for_embedding() -> Result<Self, SlabError> {
        #[cfg(all(feature = "gc-fallible-init", not(feature = "hosted")))]
        return Self::try_new();
        #[cfg(not(all(feature = "gc-fallible-init", not(feature = "hosted"))))]
        Ok(Self::new())
    }

    /// The payload must tolerate a zeroed tail and trace any owning fields
    /// it stores there. A fresh strong count is returned, even after reuse.
    pub fn try_alloc_inline(&self, value: T, bytes: usize, max_bytes: usize) -> Result<Gc<T>, SlabError> {
        if bytes == 0 { return self.try_alloc_box(value, max_bytes); }
        const { assert!(SLOTS_OFF.is_multiple_of(8)) };
        let class = class::<T>(bytes).ok_or(SlabError::Limit)?;
        let ptr = self.try_alloc(class, max_bytes)?;
        // SAFETY: class covers the complete box and requested tail. Nothing
        // can observe the uninitialized slot between reservation and write.
        unsafe {
            ptr.write(GcBox::new(value));
            storage(ptr).write_bytes(0, bytes);
            Ok(Gc::from_raw(ptr))
        }
    }
}

/// Reserve exactly the visitor storage needed for the live-object ceiling
/// and compute the separate slab growth ceiling. No heap is mutated here.
pub fn fixed_limits<T: Counted>(max_live: usize, max_chunks: usize) -> Option<(Workspace<T>, usize)> {
    let slab = max_chunks.checked_mul(CHUNK_BYTES)?;
    let bytes = max_live.checked_mul(size_of::<Gc<T>>())?;
    if bytes == 0 || slab == 0 { return None; }
    let workspace = Workspace::fixed(bytes).ok()?;
    (workspace.capacity_bytes() >= bytes).then_some((workspace, slab))
}

/// Box a heap or its owning context before it gets any slab allocations.
pub fn try_box<T>(value: T) -> Option<Box<T>> {
    #[cfg(all(feature = "gc-fallible-init", not(feature = "hosted")))]
    return Box::try_new(value).ok();
    #[cfg(not(all(feature = "gc-fallible-init", not(feature = "hosted"))))]
    Some(Box::new(value))
}
