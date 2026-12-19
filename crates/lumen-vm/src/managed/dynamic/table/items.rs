//! The elements of a table: a vector whose length lies at a known place, so compiled code that
//! appends within the capacity counts the new element itself (see [`abi::Direct::length`]).

use super::*;
use core::mem::ManuallyDrop;
use core::ptr::NonNull;

#[repr(C)]
pub struct Items {
    ptr: NonNull<Value>,
    cap: usize,
    /// As wide on every target, so compiled code stores it the same way.
    len: u64,
}

impl Default for Items {
    fn default() -> Self { Self::new() }
}

impl Drop for Items {
    fn drop(&mut self) { drop(self.take()); }
}

impl Clone for Items {
    fn clone(&self) -> Self { Self::from(self.to_vec()) }
}

impl From<Vec<Value>> for Items {
    fn from(v: Vec<Value>) -> Self {
        let mut items = Self::new();
        items.put(v);
        items
    }
}

impl core::ops::Deref for Items {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        // SAFETY: the first `len` elements are initialized and owned.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl core::ops::DerefMut for Items {
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: as above, borrowed uniquely.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<'a> IntoIterator for &'a Items {
    type Item = &'a Value;
    type IntoIter = core::slice::Iter<'a, Value>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<'a> IntoIterator for &'a mut Items {
    type Item = &'a mut Value;
    type IntoIter = core::slice::IterMut<'a, Value>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}

/// Puts the vector back when [`Items::vec`] ends, also by a panic.
struct Lent<'a> {
    to: &'a mut Items,
    v: ManuallyDrop<Vec<Value>>,
}

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        // SAFETY: taken once, here.
        let v = unsafe { ManuallyDrop::take(&mut self.v) };
        self.to.put(v);
    }
}

impl Items {
    pub const fn new() -> Self { Self { ptr: NonNull::dangling(), cap: 0, len: 0 } }

    fn take(&mut self) -> Vec<Value> {
        // SAFETY: the parts came from a vector of this type, see `put`.
        let v = unsafe { Vec::from_raw_parts(self.ptr.as_ptr(), self.len as usize, self.cap) };
        (self.ptr, self.cap, self.len) = (NonNull::dangling(), 0, 0);
        v
    }

    fn put(&mut self, v: Vec<Value>) {
        let mut v = ManuallyDrop::new(v);
        self.ptr = NonNull::new(v.as_mut_ptr()).unwrap_or(NonNull::dangling());
        self.cap = v.capacity();
        self.len = v.len() as u64;
    }

    /// Run `f` on the elements as a vector.
    pub fn vec<T>(&mut self, f: impl FnOnce(&mut Vec<Value>) -> T) -> T {
        let v = ManuallyDrop::new(self.take());
        let mut lent = Lent { to: self, v };
        f(&mut lent.v)
    }

    pub fn into_vec(mut self) -> Vec<Value> { self.take() }

    /// Where the length is, for compiled code.
    pub(super) fn length_address(&mut self) -> u64 { core::ptr::from_mut(&mut self.len) as usize as u64 }

    pub fn capacity(&self) -> usize { self.cap }

    pub fn push(&mut self, value: Value) {
        if (self.len as usize) < self.cap {
            // SAFETY: within the capacity, past the initialized elements.
            unsafe { self.ptr.as_ptr().add(self.len as usize).write(value) };
            self.len += 1;
        } else {
            self.vec(|v| v.push(value));
        }
    }

    pub fn pop(&mut self) -> Option<Value> { self.vec(Vec::pop) }
    pub fn try_reserve(&mut self, n: usize) -> Result<(), alloc::collections::TryReserveError> { self.vec(|v| v.try_reserve(n)) }
    pub fn try_reserve_exact(&mut self, n: usize) -> Result<(), alloc::collections::TryReserveError> { self.vec(|v| v.try_reserve_exact(n)) }
    pub fn insert(&mut self, at: usize, value: Value) { self.vec(|v| v.insert(at, value)) }
    pub fn remove(&mut self, at: usize) -> Value { self.vec(|v| v.remove(at)) }
    pub fn truncate(&mut self, n: usize) { self.vec(|v| v.truncate(n)) }
    pub fn clear(&mut self) { self.vec(Vec::clear) }
    pub fn shrink_to(&mut self, n: usize) { self.vec(|v| v.shrink_to(n)) }
    pub fn resize(&mut self, n: usize, value: Value) { self.vec(|v| v.resize(n, value)) }
    pub fn retain(&mut self, f: impl FnMut(&Value) -> bool) { self.vec(|v| v.retain(f)) }
    pub fn extend(&mut self, values: impl IntoIterator<Item = Value>) { self.vec(|v| v.extend(values)) }
}
