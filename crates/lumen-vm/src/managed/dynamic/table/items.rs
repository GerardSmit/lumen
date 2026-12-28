//! Table elements and mutable byte buffers: a vector whose length lies at a known place, so compiled code that
//! appends within the capacity counts the new element itself (see [`abi::Direct::length`]).

use super::*;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::ptr::NonNull;

#[repr(C)]
pub struct Items<E = Value> {
    ptr: NonNull<E>,
    #[cfg(not(target_pointer_width = "64"))]
    cap: usize,
    /// As wide on every target, so compiled code stores it the same way. A look at a plain object ends with it.
    len: u64,
    #[cfg(target_pointer_width = "64")]
    cap: usize,
}

/// Set in the capacity of elements that lie in memory of their table, see [`Items::in_place`].
const IN_PLACE: usize = 1 << (usize::BITS - 1);

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!((core::mem::offset_of!(Fixed, slots) + core::mem::offset_of!(Items<Value>, len)) as i32 == abi::GROWN_COUNT_OFFSET);
    assert!(core::mem::offset_of!(Fixed, shape) as i32 == abi::GROWN_SHAPE_OFFSET);
    assert!(core::mem::offset_of!(Items<Value>, cap) as i32 == abi::LIST_CAPACITY_OFFSET);
    assert!(core::mem::offset_of!(Items<Value>, len) as i32 == abi::LIST_LENGTH_OFFSET);
    assert!(core::mem::offset_of!(Items<Value>, ptr) == 0 && IN_PLACE as u64 == abi::LIST_IN_SLOT);
};

impl<E> Default for Items<E> {
    fn default() -> Self { Self::new() }
}

impl<E> Drop for Items<E> {
    fn drop(&mut self) { if self.cap & IN_PLACE != 0 { self.empty() } else { drop(self.take()) } }
}

impl<E: Clone> Clone for Items<E> {
    fn clone(&self) -> Self { Self::from(self.to_vec()) }
}

impl<E> From<Vec<E>> for Items<E> {
    fn from(v: Vec<E>) -> Self {
        let mut items = Self::new();
        items.put(v);
        items
    }
}

impl<E> core::ops::Deref for Items<E> {
    type Target = [E];
    fn deref(&self) -> &[E] {
        // SAFETY: the first `len` elements are initialized and owned.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<E> core::ops::DerefMut for Items<E> {
    fn deref_mut(&mut self) -> &mut [E] {
        // SAFETY: as above, borrowed uniquely.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<'a, E> IntoIterator for &'a Items<E> {
    type Item = &'a E;
    type IntoIter = core::slice::Iter<'a, E>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<'a, E> IntoIterator for &'a mut Items<E> {
    type Item = &'a mut E;
    type IntoIter = core::slice::IterMut<'a, E>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}

/// Puts the vector back when [`Items::vec`] ends, also by a panic.
struct Lent<'a, E> {
    to: &'a mut Items<E>,
    v: ManuallyDrop<Vec<E>>,
}

impl<E> Drop for Lent<'_, E> {
    fn drop(&mut self) {
        // SAFETY: taken once, here.
        let v = unsafe { ManuallyDrop::take(&mut self.v) };
        self.to.put(v);
    }
}

impl<E> Items<E> {
    /// Where the capacity is.
    pub(super) const CAPACITY: usize = core::mem::offset_of!(Self, cap);

    pub const fn new() -> Self { Self { ptr: NonNull::dangling(), cap: 0, len: 0 } }

    /// No elements yet, with room for `room` of them at `at`. Elements that outgrow it move to a vector.
    ///
    /// # Safety
    /// That memory is there, and nothing else uses it, for as long as this has elements in it.
    pub(super) const unsafe fn in_place(at: NonNull<E>, room: usize) -> Self { Self { ptr: at, cap: room | IN_PLACE, len: 0 } }

    /// Have none of these elements, without a drop of any.
    ///
    /// # Safety
    /// They lie in place, and something else took what they owned.
    pub(super) unsafe fn abandon(&mut self) { self.len = 0; }

    pub(super) fn lie_in_place(&self) -> bool { self.cap & IN_PLACE != 0 }

    /// Move elements that lie in place to a vector of their own with room for `room`, at least as many as
    /// there are.
    fn move_out(&mut self, room: usize) -> Result<(), alloc::collections::TryReserveError> {
        let mut v = Vec::new();
        v.try_reserve_exact(room.max(self.len as usize))?;
        // SAFETY: there is room for all of them, and the vector owns them from here on.
        unsafe {
            core::ptr::copy_nonoverlapping(self.ptr.as_ptr(), v.as_mut_ptr(), self.len as usize);
            v.set_len(self.len as usize);
        }
        self.put(v);
        Ok(())
    }

    fn take(&mut self) -> Vec<E> {
        if self.cap & IN_PLACE != 0 {
            let mut v = Vec::with_capacity(self.len as usize);
            // SAFETY: as in `move_out`.
            unsafe {
                core::ptr::copy_nonoverlapping(self.ptr.as_ptr(), v.as_mut_ptr(), self.len as usize);
                v.set_len(self.len as usize);
            }
            (self.ptr, self.cap, self.len) = (NonNull::dangling(), 0, 0);
            return v;
        }
        // SAFETY: the parts came from a vector of this type, see `put`.
        let v = unsafe { Vec::from_raw_parts(self.ptr.as_ptr(), self.len as usize, self.cap) };
        (self.ptr, self.cap, self.len) = (NonNull::dangling(), 0, 0);
        v
    }

    fn put(&mut self, v: Vec<E>) {
        let mut v = ManuallyDrop::new(v);
        self.ptr = NonNull::new(v.as_mut_ptr()).unwrap_or(NonNull::dangling());
        self.cap = v.capacity();
        self.len = v.len() as u64;
    }

    /// Run `f` on the elements as a vector.
    pub fn vec<T>(&mut self, f: impl FnOnce(&mut Vec<E>) -> T) -> T {
        let v = ManuallyDrop::new(self.take());
        let mut lent = Lent { to: self, v };
        f(&mut lent.v)
    }

    pub fn into_vec(mut self) -> Vec<E> { self.take() }

    /// Where the length is, for compiled code.
    pub(super) fn length_address(&mut self) -> u64 { core::ptr::from_mut(&mut self.len) as usize as u64 }

    /// The buffer stays in its GC object. Read both fields afresh after any
    /// operation that can replace the vector, including a failed edit.
    #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
    pub(in super::super) fn addresses(&self) -> (u64, u64) {
        (core::ptr::from_ref(&self.ptr) as usize as u64, core::ptr::from_ref(&self.len) as usize as u64)
    }

    pub fn capacity(&self) -> usize { self.cap & !IN_PLACE }

    /// The room behind the elements.
    pub(in super::super) fn spare(&mut self) -> &mut [MaybeUninit<E>] {
        let len = self.len as usize;
        // SAFETY: the room up to the capacity belongs to this alone, and may hold anything.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr().add(len).cast(), self.capacity() - len) }
    }

    /// Count the first `n` places of [`Items::spare`] as elements.
    ///
    /// # Safety
    /// They were written.
    pub(in super::super) unsafe fn grew(&mut self, n: usize) { self.len += n as u64; }

    /// Free the storage and no element.
    ///
    /// # Safety
    /// Nothing uses or drops these elements after that.
    pub(in super::super) unsafe fn free(this: *const Self) {
        let Self { ptr, cap, .. } = &*this;
        if cap & IN_PLACE == 0 { drop(Vec::from_raw_parts(ptr.as_ptr(), 0, *cap)); }
    }

    /// Drop every element and keep the storage.
    pub(super) fn empty(&mut self) {
        let count = core::mem::replace(&mut self.len, 0) as usize;
        // SAFETY: these elements were initialized and owned, and count no more.
        unsafe { core::ptr::drop_in_place(core::ptr::slice_from_raw_parts_mut(self.ptr.as_ptr(), count)) }
    }
}

#[cfg(all(test, feature = "aot-buffer", target_pointer_width = "64"))]
#[test]
fn packed_view_header_tracks_replacement_and_transfer() {
    let mut buffer = Items::from(alloc::vec![3u8; 8]);
    let fields = buffer.addresses();
    buffer.vec(|v| *v = alloc::vec![5; 4096]);
    assert_eq!(fields, buffer.addresses());
    assert_eq!(buffer.len, 4096);
    assert_eq!(buffer.ptr.as_ptr(), buffer.as_mut_ptr());
    let moved = buffer.vec(core::mem::take);
    assert_eq!(fields, buffer.addresses());
    assert_eq!(buffer.len, 0);
    assert_eq!(moved[4095], 5);
}

impl Items {
    pub fn push(&mut self, value: Value) {
        if (self.len as usize) < self.capacity() {
            // SAFETY: within the capacity, past the initialized elements.
            unsafe { self.ptr.as_ptr().add(self.len as usize).write(value) };
            self.len += 1;
        } else if self.lie_in_place() {
            let mut v = Vec::with_capacity(2 * self.capacity().max(2));
            self.vec(|old| v.append(old));
            v.push(value);
            self.put(v);
        } else {
            self.vec(|v| v.push(value));
        }
    }

    pub fn pop(&mut self) -> Option<Value> {
        self.len = self.len.checked_sub(1)?;
        // SAFETY: this element was initialized, and counts no more.
        Some(unsafe { self.ptr.as_ptr().add(self.len as usize).read() })
    }
    pub fn try_reserve(&mut self, n: usize) -> Result<(), alloc::collections::TryReserveError> {
        let wanted = (self.len as usize).saturating_add(n);
        if self.cap & IN_PLACE == 0 { return self.vec(|v| v.try_reserve(n)); }
        if wanted <= self.capacity() { Ok(()) } else { self.move_out(wanted.max(2 * self.capacity())) }
    }
    pub fn try_reserve_exact(&mut self, n: usize) -> Result<(), alloc::collections::TryReserveError> {
        let wanted = (self.len as usize).saturating_add(n);
        if self.cap & IN_PLACE == 0 { return self.vec(|v| v.try_reserve_exact(n)); }
        if wanted <= self.capacity() { Ok(()) } else { self.move_out(wanted) }
    }
    pub fn insert(&mut self, at: usize, value: Value) { self.vec(|v| v.insert(at, value)) }
    pub fn remove(&mut self, at: usize) -> Value {
        if !self.lie_in_place() { return self.vec(|v| v.remove(at)); }
        self[at..].rotate_left(1);
        self.pop().expect("an element at this position")
    }
    pub fn truncate(&mut self, n: usize) {
        if !self.lie_in_place() { return self.vec(|v| v.truncate(n)); }
        while self.len > n as u64 { self.pop(); }
    }
    pub fn clear(&mut self) { self.empty() }
    pub fn shrink_to(&mut self, n: usize) { self.vec(|v| v.shrink_to(n)) }
    pub fn resize(&mut self, n: usize, value: Value) { self.vec(|v| v.resize(n, value)) }
    pub fn retain(&mut self, f: impl FnMut(&Value) -> bool) { self.vec(|v| v.retain(f)) }
    pub fn extend(&mut self, values: impl IntoIterator<Item = Value>) { self.vec(|v| v.extend(values)) }
}
