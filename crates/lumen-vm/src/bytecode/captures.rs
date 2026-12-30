//! The values of a closure.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

use super::step::copy_val;
use super::Lang;

/// A value that a new closure captures.
pub trait Captured<L: Lang> {
    fn value(&self) -> &L::Value;
    fn take(self) -> L::Value;
}

/// One that stays where it is, so that looking at it copies nothing.
pub struct Lent<'a, L: Lang>(pub &'a L::Value);

/// One that is there for the closure.
pub struct Given<L: Lang>(pub L::Value);

impl<L: Lang> Captured<L> for Lent<'_, L> {
    #[inline(always)]
    fn value(&self) -> &L::Value {
        self.0
    }

    #[inline(always)]
    fn take(self) -> L::Value {
        copy_val::<L>(self.0)
    }
}

impl<L: Lang> Captured<L> for Given<L> {
    #[inline(always)]
    fn value(&self) -> &L::Value {
        &self.0
    }

    #[inline(always)]
    fn take(self) -> L::Value {
        self.0
    }
}

/// The values a closure captured: in an allocation of their own, or with the closure in one that its
/// language has for both ([`Captures::beside`]).
pub struct Captures<V> {
    at: NonNull<V>,
    len: u32,
    own: bool,
    of: PhantomData<V>,
}

impl<V> Captures<V> {
    /// Where native code finds the address of the values, and how many there are. The rest is zero in
    /// what [`Captures::beside`] gives.
    #[cfg(feature = "jit")]
    pub const AT: usize = std::mem::offset_of!(Captures<V>, at);
    #[cfg(feature = "jit")]
    pub const LEN: usize = std::mem::offset_of!(Captures<V>, len);

    /// The `len` values at `at`.
    ///
    /// # Safety
    /// They are there and belong to nothing else, and that is where they are for as long as the closure
    /// lives.
    #[inline(always)]
    pub unsafe fn beside(at: NonNull<V>, len: usize) -> Captures<V> {
        Captures { at, len: len as u32, own: false, of: PhantomData }
    }

    /// The bytes that they take beside the closure itself.
    #[inline(always)]
    pub fn bytes(&self) -> usize {
        if self.own { size_of_val(&**self) } else { 0 }
    }

    /// Hand the values to `to`, which leaves none.
    #[inline(always)]
    pub fn take(&mut self, mut to: impl FnMut(V)) {
        let all = ManuallyDrop::new(std::mem::take(self));
        if all.own {
            // SAFETY: the allocation of `From<Box<[V]>>`, which nothing else frees now.
            unsafe { Box::from_raw(all.slice()) }.into_vec().into_iter().for_each(to);
            return;
        }
        for k in 0..all.len as usize {
            // SAFETY: each is read once and not dropped here.
            to(unsafe { all.at.add(k).read() });
        }
    }

    #[inline(always)]
    fn slice(&self) -> *mut [V] {
        std::ptr::slice_from_raw_parts_mut(self.at.as_ptr(), self.len as usize)
    }
}

impl<V> From<Box<[V]>> for Captures<V> {
    #[inline]
    fn from(values: Box<[V]>) -> Self {
        let len = u32::try_from(values.len()).expect("captured values");
        Captures { at: NonNull::from(Box::leak(values)).cast(), len, own: true, of: PhantomData }
    }
}

impl<V> FromIterator<V> for Captures<V> {
    fn from_iter<I: IntoIterator<Item = V>>(values: I) -> Self {
        values.into_iter().collect::<Box<[V]>>().into()
    }
}

impl<V> Default for Captures<V> {
    #[inline]
    fn default() -> Self {
        Captures { at: NonNull::dangling(), len: 0, own: false, of: PhantomData }
    }
}

impl<V: Clone> Clone for Captures<V> {
    /// The same values, in an allocation of their own.
    fn clone(&self) -> Self {
        self.iter().cloned().collect()
    }
}

impl<V> Deref for Captures<V> {
    type Target = [V];
    #[inline(always)]
    fn deref(&self) -> &[V] {
        // SAFETY: they are there for as long as this is.
        unsafe { &*self.slice() }
    }
}

impl<V> DerefMut for Captures<V> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [V] {
        // SAFETY: as for `deref`, and they belong to nothing else.
        unsafe { &mut *self.slice() }
    }
}

impl<V> Drop for Captures<V> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: they are dropped once, and their allocation is that of `From<Box<[V]>>`.
        unsafe {
            if self.own {
                drop(Box::from_raw(self.slice()));
            } else {
                self.slice().drop_in_place();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::MaybeUninit;
    use std::rc::Rc;

    #[test]
    fn values_are_dropped_once_wherever_they_are() {
        let held = Rc::new(7);
        let count = |n: usize| assert_eq!(Rc::strong_count(&held), n);

        let mut own: Captures<Rc<i32>> = vec![held.clone(), held.clone()].into_boxed_slice().into();
        let copy = own.clone();
        count(5);
        assert_eq!((copy.len(), *copy[1]), (2, 7));
        drop(copy);
        count(3);

        let mut place = [const { MaybeUninit::<Rc<i32>>::uninit() }; 3];
        for p in &mut place {
            p.write(held.clone());
        }
        // SAFETY: `place` holds them and outlives both.
        let mut beside = unsafe { Captures::beside(NonNull::from(&mut place).cast::<Rc<i32>>(), 3) };
        let other = beside.clone();
        count(9);
        drop(other);
        let mut taken = Vec::new();
        beside.take(|v| taken.push(v));
        assert!(beside.is_empty());
        count(6);
        drop((taken, beside));
        count(3);

        own.take(drop);
        count(1);
        assert!(own.is_empty() && Captures::<Rc<i32>>::default().is_empty());
    }
}
