//! Table elements and mutable byte buffers: a vector whose length lies at a known place, so compiled code that
//! appends within the capacity counts the new element itself (see [`abi::Direct::length`]).

use super::*;
use core::mem::{ManuallyDrop, MaybeUninit};
use crate::table::lent::{self, Place, OWNERS};
use core::ptr::NonNull;

/// Three words of 64 bits on every target, so that compiled code reads and writes them the same way.
#[repr(C, align(8))]
pub struct Items<E: Element = Value> {
    #[cfg(all(not(target_pointer_width = "64"), target_endian = "big"))]
    high: u32,
    ptr: NonNull<E>,
    #[cfg(all(not(target_pointer_width = "64"), target_endian = "little"))]
    high: u32,
    /// A look at a plain object ends with it.
    len: u64,
    cap: u64,
}

/// Set in the capacity of elements that lie in memory of their table, see [`Items::in_place`].
const IN_PLACE: u64 = abi::LIST_IN_SLOT;
/// Set in the capacity of elements that something else counts as an owner of, see [`Items::borrowing`].
const BORROWS: u64 = 1 << 62;
/// Set beside [`BORROWS`] when the elements are exactly those of the list that is the only owner, in any order.
const WHOLE: u64 = 1 << 61;

/// One change of borrowed elements, in the three bits below that. After as many as there are the next one counts them.
const CHANGE: u64 = 1 << 58;
const CHANGES: u64 = lent::CHANGES as u64 * CHANGE;
const FLAGS: u64 = IN_PLACE | BORROWS | WHOLE | CHANGES;
/// Set beside [`BORROWS`] when the elements also lie in the memory of their only owner. The address of that is where
/// the capacity otherwise is.
const VIEW: u64 = CHANGE >> 1;

/// What [`Items`] can hold.
pub trait Element: Sized {
    /// Count this as an owner of what the elements borrow. See [`Items::borrowing`].
    fn own(_items: &mut Items<Self>) {}
    /// Give up what is borrowed.
    fn give_back(_items: &mut Items<Self>) {}
}

impl Element for u8 {}

#[cfg(test)]
#[test]
fn dropping_items_releases_each_owner_once() {
    struct Count<'a>(&'a core::cell::Cell<usize>);
    impl Element for Count<'_> {}
    impl Drop for Count<'_> {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }
    let count = core::cell::Cell::new(0);
    drop(Items::from(alloc::vec![Count(&count), Count(&count)]));
    assert_eq!(count.get(), 2);
    let mut slot = ManuallyDrop::new(Count(&count));
    // SAFETY: slot remains initialized and exclusively owned by items.
    let items = unsafe { Items::adopt(NonNull::from(&mut *slot), 1, 1) };
    drop(items);
    assert_eq!(count.get(), 3);
    drop(Items::borrowing(2).unwrap());
}

const _: () = {
    assert!((core::mem::offset_of!(Fixed, slots) + core::mem::offset_of!(Items<Value>, len)) as i32 == abi::GROWN_COUNT_OFFSET);
    assert!(core::mem::offset_of!(Fixed, shape) as i32 == abi::GROWN_SHAPE_OFFSET);
    assert!(core::mem::offset_of!(Items<Value>, cap) as i32 == abi::LIST_CAPACITY_OFFSET);
    assert!(core::mem::offset_of!(Items<Value>, len) as i32 == abi::LIST_LENGTH_OFFSET);
    assert!(core::mem::size_of::<Items<Value>>() == 24);
    #[cfg(target_pointer_width = "64")]
    assert!(core::mem::offset_of!(Items<Value>, ptr) == 0);
};

impl<E: Element> Default for Items<E> {
    fn default() -> Self { Self::new() }
}

impl<E: Element> Drop for Items<E> {
    fn drop(&mut self) {
        if self.cap & BORROWS != 0 { E::give_back(self); }
        // give_back has released every borrow. Destruction never needs
        // to acquire ownership or copy elements out of inline storage.
        if self.cap & IN_PLACE != 0 { self.empty() } else { drop(self.take_vector()) }
    }
}

impl<E: Element + Clone> Clone for Items<E> {
    fn clone(&self) -> Self { Self::from(self.to_vec()) }
}

impl<E: Element> From<Vec<E>> for Items<E> {
    fn from(v: Vec<E>) -> Self {
        let mut items = Self::new();
        items.put(v);
        items
    }
}

impl<E: Element> core::ops::Deref for Items<E> {
    type Target = [E];
    fn deref(&self) -> &[E] {
        // SAFETY: the first `len` elements are initialized and owned.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<E: Element> core::ops::DerefMut for Items<E> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [E] {
        if self.cap & BORROWS != 0 { E::own(self); }
        // SAFETY: as above, borrowed uniquely.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len as usize) }
    }
}

impl<'a, E: Element> IntoIterator for &'a Items<E> {
    type Item = &'a E;
    type IntoIter = core::slice::Iter<'a, E>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<'a, E: Element> IntoIterator for &'a mut Items<E> {
    type Item = &'a mut E;
    type IntoIter = core::slice::IterMut<'a, E>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}

/// Puts the vector back when [`Items::vec`] ends, also by a panic.
struct Lent<'a, E: Element> {
    to: &'a mut Items<E>,
    v: ManuallyDrop<Vec<E>>,
}

impl<E: Element> Drop for Lent<'_, E> {
    fn drop(&mut self) {
        // SAFETY: taken once, here.
        let v = unsafe { ManuallyDrop::take(&mut self.v) };
        self.to.put(v);
    }
}

impl<E: Element> Items<E> {
    /// Where the capacity is.
    pub(super) const CAPACITY: usize = core::mem::offset_of!(Self, cap);

    const fn of(ptr: NonNull<E>, len: usize, cap: u64) -> Self {
        Self { #[cfg(not(target_pointer_width = "64"))] high: 0, ptr, len: len as u64, cap }
    }

    pub const fn new() -> Self { Self::of(NonNull::dangling(), 0, 0) }

    /// No elements yet, with room for `room` of them at `at`. Elements that outgrow it move to a vector.
    ///
    /// # Safety
    /// That memory is there, and nothing else uses it, for as long as this has elements in it.
    pub(super) const unsafe fn in_place(at: NonNull<E>, room: usize) -> Self { Self::of(at, 0, room as u64 | IN_PLACE) }

    /// The same with the first `count` elements that are there already.
    ///
    /// # Safety
    /// As for [`Items::in_place`], and these elements have no other owner that drops them.
    pub(super) const unsafe fn adopt(at: NonNull<E>, room: usize, count: usize) -> Self { Self::of(at, count, room as u64 | IN_PLACE) }

    pub(in super::super) fn lie_in_place(&self) -> bool { self.cap & IN_PLACE != 0 }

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
        if self.cap & BORROWS != 0 { E::own(self); }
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
        self.take_vector()
    }

    fn take_vector(&mut self) -> Vec<E> {
        debug_assert_eq!(self.cap & (IN_PLACE | BORROWS), 0);
        // SAFETY: the parts came from a vector of this type, see `put`.
        let v = unsafe { Vec::from_raw_parts(self.ptr.as_ptr(), self.len as usize, self.cap as usize) };
        (self.ptr, self.cap, self.len) = (NonNull::dangling(), 0, 0);
        v
    }

    fn put(&mut self, v: Vec<E>) {
        let mut v = ManuallyDrop::new(v);
        self.ptr = NonNull::new(v.as_mut_ptr()).unwrap_or(NonNull::dangling());
        self.cap = v.capacity() as u64;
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

    pub fn capacity(&self) -> usize {
        if self.cap & (IN_PLACE | BORROWS) == 0 { return self.cap as usize; }
        if self.views() { self.len as usize } else { (self.cap & !FLAGS) as usize }
    }

    /// Whether the elements lie in the memory of another list.
    #[inline(always)]
    fn views(&self) -> bool { self.cap & (BORROWS | VIEW) == BORROWS | VIEW }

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

    /// Free the storage and nothing that is in it.
    ///
    /// # Safety
    /// Nothing uses or drops what this [owns](Items::owned) after that.
    pub(in super::super) unsafe fn free(this: *const Self) {
        let Self { ptr, cap, .. } = &*this;
        if (*this).views() { return; }
        let room = (*this).capacity() + if cap & BORROWS != 0 { OWNERS } else { 0 };
        if cap & IN_PLACE == 0 { drop(Vec::from_raw_parts(ptr.as_ptr(), 0, room)); }
    }

    /// Have no elements, without a drop of any.
    pub(super) fn abandon(&mut self) { self.len = 0; }

    /// Drop every element and keep the storage.
    pub(super) fn empty(&mut self) {
        if self.cap & BORROWS != 0 { E::give_back(self); }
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

impl Element for Value {
    #[cold]
    #[inline(never)]
    fn own(items: &mut Items) {
        if items.views() && !items.reclaim() { *items = Items::from(items.to_vec()); }
        if !items.borrows() { return; }
        let whole = items.cap & WHOLE != 0;
        let owners = items.unborrow();
        // Where no one else borrows from the list that has the same elements, its counts are the ones of these.
        let given = whole && owners[0].payload().is_some_and(|p| p.strong() == 1)
            && owners[0].edit_table(|t| { t.items.len = 0; t.expose(); }).is_some();
        if !given { items.iter().for_each(Value::share); }
    }

    fn give_back(items: &mut Items) {
        items.len = 0;
        if let Some(owner) = items.viewed() {
            (items.ptr, items.cap) = (NonNull::dangling(), 0);
            drop(ManuallyDrop::into_inner(owner));
            return;
        }
        drop(items.unborrow());
    }
}

/// Elements that this has no owners of. A copy of a long list then costs no more than its memory, however many
/// lists have the same elements: one list has the counts, which no program sees, and is one of the at most [`OWNERS`]
/// owners of every other one. They are behind the capacity, where any but the first can also be an element that was
/// put in later. A list that is changed more than a few times counts its elements after all: compiled code does not write
/// borrowed ones, and an owner keeps those that were taken out. Such elements are never holes and never lie in place.
///
/// Before the first change they also stay in the memory of that list, which does not change while anything borrows from
/// it. Only the owner of such a view can borrow its own elements, and what takes a part of them then does so from the
/// same owners.
impl Items {
    /// The elements `run` of the list `owner`, which no program sees. None where the system has marks of its own in the
    /// upper bits of addresses.
    pub(in super::super) fn of_owner(owner: &Value, run: &[Value]) -> Option<Self> {
        if owner.word().bits & (FLAGS | VIEW) != 0 { return None; }
        let owner = ManuallyDrop::new(owner.clone());
        debug_assert!(owner.tag() == abi::REF && owner.word().aux == 0);
        let first = NonNull::from(run).cast();
        Some(Self::of(first, run.len(), owner.word().bits | BORROWS | VIEW))
    }

    /// The list in whose memory the elements lie, which this has a count of.
    fn viewed(&self) -> Option<ManuallyDrop<Value>> {
        // SAFETY: the count is that of `of_owner`.
        self.views().then(|| unsafe { core::mem::transmute(Word { tag: abi::REF, aux: 0, bits: self.cap & !(FLAGS | VIEW) }) })
    }

    /// The part of the elements that is `range`, where they lie in the memory of another list, as long as that does not
    /// stay for a few of its elements.
    pub(in super::super) fn part(&self, range: core::ops::Range<usize>) -> Option<Self> {
        let owner = self.viewed()?;
        let all = owner.read_table(|t| t.items.len())?;
        let run = self.get(range)?;
        if !lent::worth(run.len(), all) { return None; }
        let mut items = Self::of_owner(&owner, run)?;
        if run.len() == all { items.set_whole(); }
        Some(items)
    }

    /// Have the elements and the counts of the list that they lie in, if they are all of it and nothing else borrows
    /// from it.
    fn reclaim(&mut self) -> bool {
        let Some(owner) = self.viewed().filter(|_| self.whole()) else { return false };
        if owner.payload().is_none_or(|p| p.strong() != 1) { return false; }
        let Some(items) = owner.edit_table(|t| { let items = core::mem::take(&mut t.items); t.expose(); items }) else { return false };
        *self = items;
        true
    }

    /// Have the elements in memory of their own before one changes. They can have owners of their own then, too. False
    /// when memory ran out.
    #[inline(always)]
    fn detach(&mut self) -> bool { !self.views() || self.leave_view() }

    #[cold]
    #[inline(never)]
    fn leave_view(&mut self) -> bool {
        if self.reclaim() { return true; }
        let Some(owner) = self.viewed() else { return true };
        let Some(mut items) = Self::borrowing(self.len as usize) else { return false };
        items.borrow(self);
        items.borrow_like(self);
        // Where the owner borrows its own elements, those are what `whole` is about here.
        if self.whole() && owner.read_table(|t| !t.items.borrows() || t.items.whole()) == Some(true) { items.set_whole(); }
        *self = items;
        true
    }

    /// No elements yet, with room for `count` that something else owns and for a few more. None when memory ran out.
    pub(in super::super) fn borrowing(count: usize) -> Option<Self> {
        let mut words = Vec::new();
        words.try_reserve_exact(count.checked_add(2 * OWNERS)?).ok()?;
        if words.capacity() as u64 >= VIEW { return None; }
        let mut items = Self::new();
        items.put(words);
        items.cap -= OWNERS as u64;
        for i in 0..OWNERS {
            // SAFETY: there is room for so many behind the capacity.
            unsafe { items.ptr.as_ptr().add(items.cap as usize + i).write(Value::NIL) }
        }
        items.cap |= BORROWS;
        Some(items)
    }

    pub(in super::super) fn borrows(&self) -> bool { self.cap & BORROWS != 0 }

    /// Whether another list could have the elements in this memory, while this one looks at them there.
    pub(in super::super) fn movable(&self) -> bool { !self.views() && !self.lie_in_place() }

    /// Whether these are all the elements of their only owner.
    pub(in super::super) fn whole(&self) -> bool { self.cap & WHOLE != 0 }

    pub(in super::super) fn set_whole(&mut self) { self.cap |= WHOLE; }

    /// Whether no element is missing.
    pub(in super::super) fn dense(&self) -> bool { self.borrows() || self.iter().fold(true, |all, v| all & (v.tag() != abi::HOLE)) }

    /// What elements are borrowed from, NIL for none, or nothing where they are not.
    pub(in super::super) fn owners(&self) -> Owners<'_> {
        if self.cap & BORROWS == 0 { return Owners::Here(&[]); }
        if let Some(owner) = self.viewed() { return Owners::Viewed(owner); }
        // SAFETY: they are there and initialized as long as the flag is set.
        Owners::Here(unsafe { core::slice::from_raw_parts(self.ptr.as_ptr().add(self.capacity()), OWNERS) })
    }

    /// The values that this is an owner of.
    #[inline(always)]
    pub(in super::super) fn owned(&self) -> Owners<'_> { if self.cap & BORROWS != 0 { self.owners() } else { Owners::Here(self) } }

    /// Have owners of all elements here.
    pub(in super::super) fn settle(&mut self) { if self.borrows() { Element::own(self); } }

    /// Have ordinary elements, for which no owners are counted yet, and nothing behind them.
    fn unborrow(&mut self) -> [Value; OWNERS] {
        let room = self.capacity();
        // SAFETY: as in `owners`. They are read once, and count as spare room after.
        let owners = unsafe { self.ptr.as_ptr().add(room).cast::<[Value; OWNERS]>().read() };
        self.cap = (room + OWNERS) as u64;
        owners
    }

    /// Have `owner` be one of the owners, unless it is. False when there is no room for one more.
    pub(in super::super) fn borrow_from(&mut self, owner: &Value) -> bool {
        debug_assert!(self.borrows() && !self.views());
        let at = match lent::place(&self.owners(), |v| v.same(owner), Value::is_nil) {
            Place::There => return true,
            Place::Full => return false,
            Place::At(at) => at,
        };
        // SAFETY: as in `owners`, borrowed uniquely. A NIL is there.
        unsafe { self.ptr.as_ptr().add(self.capacity() + at).write(owner.clone()) };
        true
    }

    /// Have the owners of the elements of `other`. False when there is no room for all of them.
    pub(in super::super) fn borrow_like(&mut self, other: &Self) -> bool {
        let mut all = |owners: &[Value]| owners.iter().filter(|v| !v.is_nil()).all(|v| self.borrow_from(v));
        let owners = other.owners();
        if other.views() {
            let own = owners[0].read_table(|t| t.items.borrows().then(|| all(&t.items.owners()))).flatten();
            return own.unwrap_or_else(|| all(&owners));
        }
        all(&owners)
    }

    /// Append elements that an owner has.
    pub(in super::super) fn borrow(&mut self, run: &[Value]) {
        debug_assert!(self.borrows() && run.iter().all(|v| v.tag() != abi::HOLE));
        let to = &mut self.spare()[..run.len()];
        // SAFETY: both are as long, and `to` is borrowed uniquely. An owner has the counts.
        unsafe {
            core::ptr::copy_nonoverlapping(run.as_ptr(), to.as_mut_ptr().cast(), run.len());
            self.grew(run.len());
        }
    }

    /// Note one more change of borrowed elements. False when it is time to count them.
    fn change(&mut self) -> bool {
        if self.cap & CHANGES == CHANGES { return false; }
        self.cap = (self.cap & !WHOLE) + CHANGE;
        true
    }

    /// Have an owner for `value`, which an element will be. False when that takes a count of all of them.
    fn accept(&mut self, value: &Value) -> bool {
        value.tag() != abi::HOLE && self.change() && (!abi::counted(value.tag()) || self.borrow_from(value))
    }

    /// Put `value` in the place of an element, which it gives back.
    pub(in super::super) fn replace(&mut self, at: usize, value: Value) -> Value {
        if self.detach() && self.borrows() && at < self.len as usize && self.accept(&value) {
            let old = self[at].clone();
            // SAFETY: that element is there. Neither it nor the new one has a count here.
            unsafe { self.ptr.as_ptr().add(at).cast::<Word>().write(value.word()) };
            return old;
        }
        core::mem::replace(&mut self[at], value)
    }

    /// Replace the elements of `range` by `more`, and give back what was there, without a count of the others.
    /// None, with nothing done, when it takes one.
    pub(in super::super) fn exchange(&mut self, range: core::ops::Range<usize>, more: &[Value]) -> Option<Vec<Value>> {
        if self.reclaim() && !self.borrows() { return None; }
        let rest = (self.len as usize).checked_sub(range.end)?;
        let after = range.start + more.len() + rest;
        let counted = more.iter().filter(|v| abi::counted(v.tag())).count();
        let free = if self.views() { OWNERS - 1 } else { self.owners().iter().filter(|v| v.is_nil()).count() };
        // The owners do not stay for a few elements.
        let room = if self.views() { self.len as usize + OWNERS } else { self.capacity() };
        if range.start > range.end || after > room || after < room / 2 { return None; }
        if !self.borrows() || counted > free || more.iter().any(|v| v.tag() == abi::HOLE) { return None; }
        let mut old = Vec::new();
        old.try_reserve_exact(range.len()).ok()?;
        if self.views() {
            let mut items = Self::borrowing(self.len as usize)?;
            if !items.borrow_like(self) || !more.iter().filter(|v| abi::counted(v.tag())).all(|v| items.borrow_from(v)) { return None; }
            old.extend(self[range.clone()].iter().cloned());
            items.change();
            for run in [&self[..range.start], more, &self[range.end..]] { items.borrow(run); }
            *self = items;
            return Some(old);
        }
        if !self.change() { return None; }
        old.extend(self[range.clone()].iter().cloned());
        for v in more.iter().filter(|v| abi::counted(v.tag())) { self.borrow_from(v); }
        // SAFETY: all of it is within the capacity, and the elements between are written before they count.
        unsafe {
            let at = self.ptr.as_ptr().add(range.start);
            core::ptr::copy(at.add(range.len()), at.add(more.len()), rest);
            core::ptr::copy_nonoverlapping(more.as_ptr(), at, more.len());
        }
        self.len = after as u64;
        Some(old)
    }

    /// The elements, to change nothing but their order.
    pub(in super::super) fn order(&mut self) -> &mut [Value] {
        if !self.detach() { Element::own(self); }
        // SAFETY: as in `deref_mut`. Whoever has the counts still has the same ones.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len as usize) }
    }
}

/// What elements are borrowed from, or the elements that something owns.
pub(in super::super) enum Owners<'a> {
    Here(&'a [Value]),
    /// Not counted once more.
    Viewed(ManuallyDrop<Value>),
}

impl core::ops::Deref for Owners<'_> {
    type Target = [Value];
    #[inline(always)]
    fn deref(&self) -> &[Value] {
        match self {
            Self::Here(values) => values,
            Self::Viewed(owner) => core::slice::from_ref(owner),
        }
    }
}

impl Items {
    #[inline]
    pub fn push(&mut self, value: Value) {
        if self.cap & BORROWS == 0 && self.len < self.cap & !FLAGS {
            // SAFETY: within the capacity, past the initialized elements.
            unsafe { self.ptr.as_ptr().add(self.len as usize).write(value) };
            self.len += 1;
        } else {
            self.push_slowly(value);
        }
    }

    /// Push all of `values`.
    #[inline]
    pub(in super::super) fn append_all<const N: usize>(&mut self, values: [Value; N]) {
        if self.cap & BORROWS == 0 && (self.cap & !FLAGS).saturating_sub(self.len) >= N as u64 {
            // SAFETY: within the capacity, past the initialized elements.
            unsafe { self.ptr.as_ptr().add(self.len as usize).cast::<[Value; N]>().write(values) };
            self.len += N as u64;
        } else {
            values.into_iter().for_each(|v| self.push_slowly(v));
        }
    }

    #[inline(never)]
    fn push_slowly(&mut self, value: Value) {
        if self.detach() && self.borrows() {
            if (self.len as usize) < self.capacity() && self.accept(&value) {
                // SAFETY: within the capacity. An owner has the count.
                unsafe { self.ptr.as_ptr().add(self.len as usize).cast::<Word>().write(value.word()) };
                self.len += 1;
                return;
            }
            Element::own(self);
            return self.push(value);
        }
        if self.lie_in_place() {
            let mut v = Vec::with_capacity(2 * self.capacity().max(2));
            self.vec(|old| v.append(old));
            v.push(value);
            self.put(v);
        } else {
            self.vec(|v| v.push(value));
        }
    }

    pub fn pop(&mut self) -> Option<Value> {
        if !self.detach() || self.borrows() && !self.change() { Element::own(self); }
        self.len = self.len.checked_sub(1)?;
        if self.borrows() {
            // SAFETY: this element was initialized, and an owner still has it.
            return Some(unsafe { (*self.ptr.as_ptr().add(self.len as usize)).clone() });
        }
        // SAFETY: this element was initialized, and counts no more.
        Some(unsafe { self.ptr.as_ptr().add(self.len as usize).read() })
    }
    pub fn try_reserve(&mut self, n: usize) -> Result<(), alloc::collections::TryReserveError> {
        let wanted = (self.len as usize).saturating_add(n);
        if self.cap & BORROWS == 0 && wanted as u64 <= self.cap & !FLAGS { return Ok(()); }
        if n == 0 || self.detach() && self.borrows() && wanted <= self.capacity() { return Ok(()); }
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
    /// Have these elements instead, and give back those that were counted here.
    pub(in super::super) fn exchange_all(&mut self, values: Vec<Value>) -> Vec<Value> {
        if self.borrows() { self.empty(); }
        self.vec(|v| core::mem::replace(v, values))
    }
    pub fn shrink_to(&mut self, n: usize) { self.vec(|v| v.shrink_to(n)) }
    pub fn resize(&mut self, n: usize, value: Value) { self.vec(|v| v.resize(n, value)) }
    pub fn retain(&mut self, f: impl FnMut(&Value) -> bool) { self.vec(|v| v.retain(f)) }
    pub fn extend(&mut self, values: impl IntoIterator<Item = Value>) { self.vec(|v| v.extend(values)) }
}
