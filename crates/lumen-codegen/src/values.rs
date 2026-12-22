//! The list of values that a branch, a call or a block has.

use crate::ir::Value;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::ops::{Deref, DerefMut};

/// A list of values, of which up to [`FEW`] lie in the list itself: most lists are made, copied and
/// dropped without the heap. It aligns like a value, which keeps an instruction with lists small.
pub struct ValueList {
    len: u32,
    /// The values, or the address of [`room`] of them.
    at: MaybeUninit<[u32; 2]>,
}

const FEW: usize = 2;
const _: () = assert!(size_of::<*mut Value>() <= size_of::<[u32; 2]>() && size_of::<ValueList>() == 12);

/// How many values fit where a list of `len` keeps them.
#[inline(always)]
fn room(len: usize) -> usize {
    if len <= FEW { FEW } else { len.next_power_of_two() }
}

impl ValueList {
    #[inline(always)]
    pub const fn new() -> ValueList {
        ValueList { len: 0, at: MaybeUninit::new([0; 2]) }
    }

    #[inline(always)]
    fn is_few(&self) -> bool {
        self.len as usize <= FEW
    }

    #[inline(always)]
    fn heap(&self) -> *mut Value {
        debug_assert!(!self.is_few());
        // SAFETY: a longer list holds the address of its values, not aligned for one.
        unsafe { self.at.as_ptr().cast::<*mut Value>().read_unaligned() }
    }

    #[inline(always)]
    fn start(&self) -> *const Value {
        if self.is_few() { self.at.as_ptr().cast() } else { self.heap() }
    }

    /// Hold `len` values: those there are, and zeros after them.
    #[inline(always)]
    fn set_len(&mut self, len: usize) {
        if room(len) != room(self.len as usize) {
            self.move_to(len);
        }
        self.len = u32::try_from(len).expect("a list of values");
    }

    #[inline(never)]
    fn move_to(&mut self, len: usize) {
        let mut at = MaybeUninit::new([0; 2]);
        let keep = &self[..len.min(self.len as usize)];
        if len <= FEW {
            // SAFETY: `keep` has no more values than fit.
            unsafe { std::ptr::copy_nonoverlapping(keep.as_ptr(), at.as_mut_ptr().cast(), keep.len()) };
        } else {
            let mut values = vec![Value(0); room(len)].into_boxed_slice();
            values[..keep.len()].copy_from_slice(keep);
            // SAFETY: an address fits (checked above).
            unsafe { at.as_mut_ptr().cast::<*mut Value>().write_unaligned(Box::into_raw(values).cast()) };
        }
        self.free();
        self.at = at;
    }

    /// Give back the memory of a longer list, which is not used after.
    #[inline(always)]
    fn free(&mut self) {
        if !self.is_few() {
            let values = std::ptr::slice_from_raw_parts_mut(self.heap(), room(self.len as usize));
            // SAFETY: `move_to` made it, of this length.
            drop(unsafe { Box::from_raw(values) });
        }
    }

    #[inline(always)]
    pub fn push(&mut self, v: Value) {
        let n = self.len as usize;
        self.set_len(n + 1);
        self[n] = v;
    }

    pub fn insert(&mut self, at: usize, v: Value) {
        let n = self.len as usize;
        self.set_len(n + 1);
        self.copy_within(at..n, at + 1);
        self[at] = v;
    }

    pub fn remove(&mut self, at: usize) -> Value {
        let v = self[at];
        self.copy_within(at + 1.., at);
        self.set_len(self.len as usize - 1);
        v
    }

    pub fn truncate(&mut self, len: usize) {
        if len < self.len as usize {
            self.set_len(len);
        }
    }

    pub fn clear(&mut self) {
        self.set_len(0);
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Value) -> bool) {
        let mut n = 0;
        for k in 0..self.len as usize {
            let v = self[k];
            if keep(&v) {
                self[n] = v;
                n += 1;
            }
        }
        self.truncate(n);
    }
}

impl Drop for ValueList {
    #[inline(always)]
    fn drop(&mut self) {
        self.free();
    }
}

impl Deref for ValueList {
    type Target = [Value];
    #[inline(always)]
    fn deref(&self) -> &[Value] {
        // SAFETY: `len` values start there, and a value is an u32 in memory.
        unsafe { std::slice::from_raw_parts(self.start(), self.len as usize) }
    }
}

impl DerefMut for ValueList {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        let at = if self.is_few() { self.at.as_mut_ptr().cast() } else { self.heap() };
        // SAFETY: as in `deref`; the list owns them.
        unsafe { std::slice::from_raw_parts_mut(at, self.len as usize) }
    }
}

impl From<&[Value]> for ValueList {
    #[inline(always)]
    fn from(from: &[Value]) -> ValueList {
        let mut to = ValueList::new();
        to.set_len(from.len());
        to.copy_from_slice(from);
        to
    }
}

impl From<Vec<Value>> for ValueList {
    fn from(from: Vec<Value>) -> ValueList {
        from[..].into()
    }
}

impl<const N: usize> From<[Value; N]> for ValueList {
    fn from(from: [Value; N]) -> ValueList {
        from[..].into()
    }
}

impl Clone for ValueList {
    #[inline(always)]
    fn clone(&self) -> ValueList {
        if self.is_few() { ValueList { len: self.len, at: self.at } } else { self[..].into() }
    }
}

impl Extend<Value> for ValueList {
    fn extend<I: IntoIterator<Item = Value>>(&mut self, values: I) {
        values.into_iter().for_each(|v| self.push(v));
    }
}

impl FromIterator<Value> for ValueList {
    fn from_iter<I: IntoIterator<Item = Value>>(values: I) -> ValueList {
        let mut to = ValueList::new();
        to.extend(values);
        to
    }
}

impl<'a> IntoIterator for &'a ValueList {
    type Item = &'a Value;
    type IntoIter = std::slice::Iter<'a, Value>;
    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut ValueList {
    type Item = &'a mut Value;
    type IntoIter = std::slice::IterMut<'a, Value>;
    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl IntoIterator for ValueList {
    type Item = Value;
    type IntoIter = std::vec::IntoIter<Value>;
    fn into_iter(self) -> Self::IntoIter {
        self.to_vec().into_iter()
    }
}

impl Default for ValueList {
    fn default() -> ValueList {
        ValueList::new()
    }
}

impl PartialEq for ValueList {
    fn eq(&self, other: &ValueList) -> bool {
        self[..] == other[..]
    }
}

impl Eq for ValueList {}

impl<const N: usize> PartialEq<[Value; N]> for ValueList {
    fn eq(&self, other: &[Value; N]) -> bool {
        self[..] == other[..]
    }
}

impl Hash for ValueList {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self[..].hash(h);
    }
}

impl fmt::Debug for ValueList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self[..].fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
