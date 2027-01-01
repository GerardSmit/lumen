//! The lists of values that branches, calls and blocks have, and of the instructions of a block.

use crate::ir::{Inst, Value};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::ops::{Bound, Deref, DerefMut, RangeBounds};

/// What a [`List`] holds: a number of 32 bits.
pub trait Item: Copy + Default + 'static {}

impl Item for Value {}
impl Item for Inst {}

/// A list of numbers, of which up to `FEW` lie in the list itself: most lists are made, copied, read and
/// dropped without the heap. It aligns like a number, which keeps what has lists small.
pub struct List<T: Item, const FEW: usize> {
    len: u32,
    /// The numbers, or the address of [`List::room`] of them.
    at: MaybeUninit<[T; FEW]>,
}

/// The values that a branch or a call passes and those a block takes.
pub type ValueList = List<Value, 2>;
/// The instructions of a block: as many in the list itself as leave it the size of a vector.
pub type InstList = List<Inst, 5>;

const _: () = assert!(size_of::<ValueList>() == 12 && size_of::<InstList>() == 24);

impl<T: Item, const FEW: usize> List<T, FEW> {
    const FITS: () = assert!(size_of::<T>() == 4 && size_of::<*mut T>() <= size_of::<[T; FEW]>());

    #[inline(always)]
    pub const fn new() -> Self {
        const { Self::FITS };
        List { len: 0, at: MaybeUninit::uninit() }
    }

    /// How many numbers fit where a list of `len` keeps them.
    #[inline(always)]
    fn room(len: usize) -> usize {
        if len <= FEW { FEW } else { len.next_power_of_two() }
    }

    #[inline(always)]
    fn is_few(&self) -> bool {
        self.len as usize <= FEW
    }

    #[inline(always)]
    fn heap(&self) -> *mut T {
        debug_assert!(!self.is_few());
        // SAFETY: a longer list holds the address of its numbers, not aligned for one.
        unsafe { self.at.as_ptr().cast::<*mut T>().read_unaligned() }
    }

    #[inline(always)]
    fn start(&self) -> *const T {
        if self.is_few() { self.at.as_ptr().cast() } else { self.heap() }
    }

    /// Hold `len` numbers: those there are, and any after them. The caller writes those.
    #[inline(always)]
    fn set_len(&mut self, len: usize) {
        let n = u32::try_from(len).expect("a list of 32-bit length");
        if Self::room(len) != Self::room(self.len as usize) {
            self.move_to(len);
        }
        self.len = n;
    }

    #[inline(never)]
    fn move_to(&mut self, len: usize) {
        let mut at = MaybeUninit::<[T; FEW]>::uninit();
        let keep = &self[..len.min(self.len as usize)];
        if len <= FEW {
            // SAFETY: `keep` has no more numbers than fit.
            unsafe { std::ptr::copy_nonoverlapping(keep.as_ptr(), at.as_mut_ptr().cast(), keep.len()) };
        } else {
            let mut all = vec![T::default(); Self::room(len)].into_boxed_slice();
            all[..keep.len()].copy_from_slice(keep);
            // SAFETY: an address fits (checked above).
            unsafe { at.as_mut_ptr().cast::<*mut T>().write_unaligned(Box::into_raw(all).cast()) };
        }
        self.free();
        self.at = at;
    }

    /// Give back the memory of a longer list, which is not used after.
    #[inline(always)]
    fn free(&mut self) {
        if !self.is_few() {
            let all = std::ptr::slice_from_raw_parts_mut(self.heap(), Self::room(self.len as usize));
            // SAFETY: `move_to` made it, of this length.
            drop(unsafe { Box::from_raw(all) });
        }
    }

    /// Where the numbers are, also those that `set_len` added and nothing wrote yet.
    #[inline(always)]
    fn start_mut(&mut self) -> *mut T {
        if self.is_few() { self.at.as_mut_ptr().cast() } else { self.heap() }
    }

    #[inline(always)]
    pub fn push(&mut self, v: T) {
        let n = self.len as usize;
        self.set_len(n + 1);
        // SAFETY: there is room for `n + 1`.
        unsafe { self.start_mut().add(n).write(v) };
    }

    pub fn pop(&mut self) -> Option<T> {
        let v = self.last().copied()?;
        self.set_len(self.len as usize - 1);
        Some(v)
    }

    pub fn insert(&mut self, at: usize, v: T) {
        assert!(at <= self.len());
        self.push(v);
        self[at..].rotate_right(1);
    }

    pub fn remove(&mut self, at: usize) -> T {
        let v = self[at];
        self.copy_within(at + 1.., at);
        self.set_len(self.len as usize - 1);
        v
    }

    /// Put `with` in the place of those in `range`.
    pub fn splice(&mut self, range: impl RangeBounds<usize>, with: impl IntoIterator<Item = T>) {
        let with: Self = with.into_iter().collect();
        let n = self.len as usize;
        let from = match range.start_bound() {
            Bound::Included(&k) => k,
            Bound::Excluded(&k) => k + 1,
            Bound::Unbounded => 0,
        };
        let to = match range.end_bound() {
            Bound::Included(&k) => k + 1,
            Bound::Excluded(&k) => k,
            Bound::Unbounded => n,
        };
        let tail: Self = self[to..].into();
        self.truncate(from);
        self.extend_from_slice(&with);
        self.extend_from_slice(&tail);
    }

    pub fn extend_from_slice(&mut self, from: &[T]) {
        let n = self.len as usize;
        self.set_len(n + from.len());
        // SAFETY: there is room for both, and `from`, which is borrowed, is no part of the list.
        unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), self.start_mut().add(n), from.len()) };
    }

    /// Move all of `other` behind those here.
    pub fn append(&mut self, other: &mut Self) {
        self.extend_from_slice(other);
        other.clear();
    }

    /// Take those from `at` on out.
    pub fn split_off(&mut self, at: usize) -> Self {
        let tail = self[at..].into();
        self.truncate(at);
        tail
    }

    pub fn truncate(&mut self, len: usize) {
        if len < self.len as usize {
            self.set_len(len);
        }
    }

    pub fn clear(&mut self) {
        self.set_len(0);
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        // The common case keeps the entire list. Leave the kept prefix alone.
        let Some(mut n) = self.iter().position(|v| !keep(v)) else { return };
        for k in n + 1..self.len as usize {
            let v = self[k];
            if keep(&v) {
                self[n] = v;
                n += 1;
            }
        }
        self.truncate(n);
    }

    pub fn as_slice(&self) -> &[T] {
        self
    }
}

impl<T: Item, const FEW: usize> Drop for List<T, FEW> {
    #[inline(always)]
    fn drop(&mut self) {
        self.free();
    }
}

impl<T: Item, const FEW: usize> Deref for List<T, FEW> {
    type Target = [T];
    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: `len` numbers start there.
        unsafe { std::slice::from_raw_parts(self.start(), self.len as usize) }
    }
}

impl<T: Item, const FEW: usize> DerefMut for List<T, FEW> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as in `deref`; the list owns them.
        unsafe { std::slice::from_raw_parts_mut(self.start_mut(), self.len as usize) }
    }
}

impl<T: Item, const FEW: usize> From<&[T]> for List<T, FEW> {
    #[inline(always)]
    fn from(from: &[T]) -> Self {
        let mut to = List::new();
        to.extend_from_slice(from);
        to
    }
}

impl<T: Item, const FEW: usize> From<Vec<T>> for List<T, FEW> {
    fn from(from: Vec<T>) -> Self {
        from[..].into()
    }
}

impl<T: Item, const FEW: usize, const N: usize> From<[T; N]> for List<T, FEW> {
    fn from(from: [T; N]) -> Self {
        from[..].into()
    }
}

impl<T: Item, const FEW: usize> Clone for List<T, FEW> {
    #[inline(always)]
    fn clone(&self) -> Self {
        if self.is_few() { List { len: self.len, at: self.at } } else { self[..].into() }
    }
}

impl<T: Item, const FEW: usize> Extend<T> for List<T, FEW> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        values.into_iter().for_each(|v| self.push(v));
    }
}

impl<T: Item, const FEW: usize> FromIterator<T> for List<T, FEW> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        let mut to = List::new();
        to.extend(values);
        to
    }
}

impl<'a, T: Item, const FEW: usize> IntoIterator for &'a List<T, FEW> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Item, const FEW: usize> IntoIterator for &'a mut List<T, FEW> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// The numbers of a list that is gone.
pub struct IntoIter<T: Item, const FEW: usize> {
    list: List<T, FEW>,
    at: usize,
}

impl<T: Item, const FEW: usize> Iterator for IntoIter<T, FEW> {
    type Item = T;
    #[inline(always)]
    fn next(&mut self) -> Option<T> {
        let v = self.list.get(self.at).copied()?;
        self.at += 1;
        Some(v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.list.len() - self.at;
        (left, Some(left))
    }
}

impl<T: Item, const FEW: usize> ExactSizeIterator for IntoIter<T, FEW> {}

impl<T: Item, const FEW: usize> IntoIterator for List<T, FEW> {
    type Item = T;
    type IntoIter = IntoIter<T, FEW>;
    fn into_iter(self) -> Self::IntoIter {
        IntoIter { list: self, at: 0 }
    }
}

impl<T: Item, const FEW: usize> Default for List<T, FEW> {
    fn default() -> Self {
        List::new()
    }
}

impl<T: Item + PartialEq, const FEW: usize> PartialEq for List<T, FEW> {
    fn eq(&self, other: &Self) -> bool {
        self[..] == other[..]
    }
}

impl<T: Item + Eq, const FEW: usize> Eq for List<T, FEW> {}

impl<T: Item + PartialEq, const FEW: usize, const N: usize> PartialEq<[T; N]> for List<T, FEW> {
    fn eq(&self, other: &[T; N]) -> bool {
        self[..] == other[..]
    }
}

impl<T: Item + Hash, const FEW: usize> Hash for List<T, FEW> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self[..].hash(h);
    }
}

impl<T: Item + fmt::Debug, const FEW: usize> fmt::Debug for List<T, FEW> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self[..].fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertion_and_retention_cross_the_inline_boundary_in_order() {
        let mut list = InstList::from([Inst(1), Inst(2), Inst(4), Inst(5), Inst(6)]);
        list.insert(2, Inst(3));
        list.insert(0, Inst(0));
        list.insert(7, Inst(7));
        let mut seen = Vec::new();
        list.retain(|i| {
            seen.push(i.0);
            i.0 < 3 || i.0 == 6
        });
        assert_eq!(seen, [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(list, [Inst(0), Inst(1), Inst(2), Inst(6)]);
    }

    #[test]
    fn behaves_like_a_vector_at_every_length() {
        let mut state = 7u32;
        let mut next = |n: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % n
        };
        let (mut a, mut b) = (ValueList::new(), Vec::new());
        for k in 0..20_000 {
            let v = Value(k);
            match next(8) {
                0..=2 => {
                    a.push(v);
                    b.push(v);
                }
                3 => {
                    let at = next(b.len() as u32 + 1) as usize;
                    a.insert(at, v);
                    b.insert(at, v);
                }
                4 | 5 if !b.is_empty() => {
                    let at = next(b.len() as u32) as usize;
                    assert_eq!(a.remove(at), b.remove(at));
                }
                6 if next(6) == 0 => {
                    a.retain(|v| v.0 % 3 != 0);
                    b.retain(|v| v.0 % 3 != 0);
                }
                6 => {
                    let at = next(b.len() as u32 + 1) as usize;
                    let end = at + next((b.len() - at) as u32 + 1).min(3) as usize;
                    a.splice(at..end, [v, v]);
                    b.splice(at..end, [v, v]);
                }
                7 if next(9) == 0 => {
                    assert_eq!(a.pop(), b.pop());
                    let at = next(b.len() as u32 + 1) as usize;
                    let (mut x, mut y) = (a.split_off(at), b.split_off(at));
                    assert_eq!(x[..], y[..]);
                    x.append(&mut a);
                    y.append(&mut b);
                    (a, b) = (x, y);
                }
                7 if next(30) == 0 => {
                    let n = next(5) as usize;
                    a.truncate(n);
                    b.truncate(n);
                }
                _ => assert_eq!(a.clone(), ValueList::from(b.clone())),
            }
            assert_eq!(a[..], b[..]);
        }
    }
}
