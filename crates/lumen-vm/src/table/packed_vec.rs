//! Growable packed element buffer with room at both ends.
//!
//! A `Vec<Property>` whose live run may start `head` slots into its allocation, so `shift` and
//! `unshift` move one pointer instead of every element: removing the first element advances
//! the start, and inserting before it reuses the slots freed that way (or opens a fresh run of
//! front slack). Indexed access is unchanged, and the JIT reads `ptr` and the `u32` `len`.
//!
//! A small array's buffer can instead be the element slots trailing its own heap box (`inline`):
//! the vector then owns the elements but not the memory, and outgrowing the slots moves the
//! run to an ordinary heap buffer.
//!
//! Each element is one [`DenseSlot`] (JS: a NaN-boxed word): packed elements are plain values or
//! holes, so no per-element attributes are stored. A language whose element needs anything else
//! moves the array to classic storage (see [`super::dense`]).
//!
//! Long lists that have the same elements may borrow them ([`PackedVec::lend`]), see [`super::lent`]. Those are ordinary
//! elements for all that reads them. The first change that takes a count of each makes them the vector's own.
use super::lent::{self, Place, CHANGES, KEPT, OWNERS};
use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::ops::Range;

/// A packed element slot. `pack` builds one from a language value; a hole marks an absent
/// element.
///
/// # Safety
/// A slot whose `needs_drop()` is false (holes included) must own nothing: [`PackedVec`] skips
/// dropping it and copies runs of such slots bitwise as their clones.
pub unsafe trait DenseSlot: Clone {
    type Value;
    fn pack(v: Self::Value) -> Self;
    fn is_hole(&self) -> bool;
    fn needs_drop(&self) -> bool;
    /// Specialize the start of a run for this kind of handle, if any.
    fn common_handle(&self) -> bool {
        false
    }
    /// An absent element.
    fn hole() -> Self;
    /// Whether both are the same word.
    fn same(&self, other: &Self) -> bool;
    /// A slot that keeps `elements` for others that have the same ones. They come back where there is no such thing.
    fn keep(elements: PackedVec<Self>) -> Result<Self, PackedVec<Self>> {
        Err(elements)
    }
    /// The elements that a slot made by [`Self::keep`] keeps, when nothing else has that.
    fn kept_alone(&mut self) -> Option<&mut PackedVec<Self>> {
        None
    }
    /// How many elements this slot keeps.
    fn keeps(&self) -> usize {
        0
    }
}

// SAFETY: `needs_drop` is false exactly for words that hold no counted handle (see `PackSpec`),
// and such words are plain bits.
unsafe impl<P: crate::value::PackSpec> DenseSlot for crate::value::Packed<P> {
    type Value = P::Value;
    #[inline(always)]
    fn pack(v: P::Value) -> Self {
        crate::value::Packed::pack(v)
    }
    #[inline(always)]
    fn is_hole(&self) -> bool {
        crate::value::Packed::is_hole(self)
    }
    #[inline(always)]
    fn needs_drop(&self) -> bool {
        crate::value::Packed::needs_drop(self)
    }
    #[inline(always)]
    fn common_handle(&self) -> bool {
        P::RUN_TAG == Some(self.tag())
    }
    #[inline(always)]
    fn hole() -> Self {
        // SAFETY: a hole holds no handle.
        unsafe { Self::from_bits(P::HOLE) }
    }
    #[inline(always)]
    fn same(&self, other: &Self) -> bool {
        self.bits() == other.bits()
    }
    fn keep(elements: PackedVec<Self>) -> Result<Self, PackedVec<Self>> {
        P::keep(elements)
    }
    fn kept_alone(&mut self) -> Option<&mut PackedVec<Self>> {
        P::kept_alone(self)
    }
    fn keeps(&self) -> usize {
        P::keeps(self)
    }
}

/// A slot type for layout facts that do not depend on the slot (offsets, the empty sidecar).
#[derive(Clone)]
pub(crate) struct NoSlot(#[allow(dead_code)] u64);

unsafe impl DenseSlot for NoSlot {
    type Value = u64;
    fn pack(v: u64) -> Self {
        NoSlot(v)
    }
    fn is_hole(&self) -> bool {
        self.0 == 0
    }
    fn needs_drop(&self) -> bool {
        false
    }
    fn hole() -> Self {
        NoSlot(0)
    }
    fn same(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

#[repr(C)]
pub struct PackedVec<E: DenseSlot> {
    /// First live element; `head` slots after the allocation start. Null only in the absent
    /// state ([`Self::NONE`]) a sidecar holds while its elements are not packed.
    ptr: *mut E,
    len: u32,
    /// Capacity counted from `ptr` (the allocation holds `head + cap`). None at all while the elements are borrowed, so
    /// that native code neither adds one nor writes a handle.
    cap: u32,
    /// Uninitialized slots in front of `ptr`. While the elements are borrowed there are none, and this is the capacity,
    /// behind which the [`OWNERS`] are.
    head: u32,
    /// No live element is known to be a hole. Cleared by any mutable element access that could
    /// change that; [`PackedVec::all_plain`] re-proves it with a scan.
    plain: Cell<bool>,
    /// Every live element is known to be plain and to hold no heap handle (numbers, booleans,
    /// `undefined`, `null`): copies are a `memcpy` and dropping needs no per-element work.
    /// Implies `plain`; [`PackedVec::all_flat`] re-proves it.
    flat: Cell<bool>,
    /// The slots are the element area of the owning array's heap box (see `DenseStorage`), not
    /// an allocation of this vector: never freed here.
    inline: bool,
    /// The elements are plain, and the counts of their handles are those of the owners: [`LENT`], maybe with [`WHOLE`],
    /// and how often the elements changed since.
    lent: u8,
}

const LENT: u8 = 0x40;
/// The elements are exactly those of the only owner, in any order.
const WHOLE: u8 = 0x80;
const _: () = assert!(CHANGES < LENT && std::mem::size_of::<PackedVec<NoSlot>>() == std::mem::size_of::<usize>() + 16);

#[inline]
fn is_plain<E: DenseSlot>(p: &E) -> bool {
    !p.is_hole()
}

/// Plain, and no handle to release or retain.
#[inline]
fn is_flat<E: DenseSlot>(p: &E) -> bool {
    !p.is_hole() && !p.needs_drop()
}

/// What is known of the elements that were seen so far: the proofs of a [`PackedVec`].
#[derive(Clone, Copy)]
pub(super) struct Facts {
    plain: bool,
    flat: bool,
}

impl Default for Facts {
    fn default() -> Facts {
        Facts { plain: true, flat: true }
    }
}

impl Facts {
    #[inline(always)]
    pub(super) fn see<E: DenseSlot>(&mut self, p: &E) {
        self.plain &= is_plain(p);
        self.flat &= is_flat(p);
    }
}

/// Drop `len` words at `ptr`, skipping those that hold no handle.
unsafe fn drop_elems<E: DenseSlot>(ptr: *mut E, len: usize) {
    let mut k = 0;
    while k < len && (*ptr.add(k)).common_handle() {
        std::ptr::drop_in_place(ptr.add(k));
        k += 1;
    }
    for at in k..len {
        let p = ptr.add(at);
        if (*p).needs_drop() {
            std::ptr::drop_in_place(p);
        }
    }
}

pub const PACKED_PTR: usize = std::mem::offset_of!(PackedVec<NoSlot>, ptr);
pub const PACKED_LEN: usize = std::mem::offset_of!(PackedVec<NoSlot>, len);
pub const PACKED_CAP: usize = std::mem::offset_of!(PackedVec<NoSlot>, cap);
/// The `plain` and `flat` proofs (one byte each): native code that writes a hole or a handle
/// into an element clears them.
pub const PACKED_PLAIN: usize = std::mem::offset_of!(PackedVec<NoSlot>, plain);
pub const PACKED_FLAT: usize = std::mem::offset_of!(PackedVec<NoSlot>, flat);
/// Set while the elements are borrowed. Native code that writes or takes out a handle goes another way then.
pub const PACKED_LENT: usize = std::mem::offset_of!(PackedVec<NoSlot>, lent);
const _: () = assert!(std::mem::size_of::<Cell<bool>>() == 1);

/// `n` slots, of which there are never more than a signed integer of 32 bits has: native code takes the
/// position of an element for one.
#[inline]
fn u32_len(n: usize) -> u32 {
    i32::try_from(n).expect("packed elements exceed their capacity") as u32
}

impl<E: DenseSlot> PackedVec<E> {
    /// The absent state: no packed elements (see `DenseBuffers::packed`).
    pub const NONE: Self = PackedVec {
        ptr: std::ptr::null_mut(),
        len: 0,
        cap: 0,
        head: 0,
        plain: Cell::new(true),
        flat: Cell::new(true),
        inline: false,
        lent: 0,
    };

    #[inline(always)]
    pub fn is_none(&self) -> bool {
        self.ptr.is_null()
    }

    /// Element `index`: none in the absent state, whose length is 0.
    #[inline(always)]
    pub fn item(&self, index: usize) -> Option<&E> {
        // SAFETY: the first `len` slots are live.
        (index < self.len as usize).then(|| unsafe { &*self.ptr.add(index) })
    }

    /// Packed storage over `cap` in-box slots at `buf` whose first `len` are initialized.
    ///
    /// # Safety
    /// `buf` must be the element area of the heap box holding the sidecar this vector is
    /// stored in, valid for `cap` elements for as long as that box's object lives.
    #[inline(always)]
    pub const unsafe fn inline_raw(
        buf: *mut E,
        len: usize,
        cap: usize,
    ) -> Self {
        PackedVec {
            ptr: buf,
            len: len as u32,
            cap: cap as u32,
            head: 0,
            plain: Cell::new(len == 0),
            flat: Cell::new(len == 0),
            inline: true,
            lent: 0,
        }
    }

    pub fn with_capacity(n: usize) -> Self {
        Self::from(Vec::with_capacity(n))
    }

    /// The buffer as an ordinary vector of capacity at least `min_cap`: the live run is moved
    /// down to the allocation start, or out of in-box slots into a fresh allocation.
    pub fn into_vec(mut self, min_cap: usize) -> Vec<E> {
        self.settle();
        let me = ManuallyDrop::new(self);
        let len = me.len as usize;
        unsafe {
            if me.inline {
                let mut v = Vec::with_capacity(min_cap.max(len));
                std::ptr::copy_nonoverlapping(me.ptr, v.as_mut_ptr(), len);
                v.set_len(len);
                return v;
            }
            let base = me.ptr.sub(me.head as usize);
            if me.head != 0 {
                std::ptr::copy(me.ptr, base, len);
            }
            Vec::from_raw_parts(base, len, (me.cap + me.head) as usize)
        }
    }

    /// Whether every element is a plain data property (see `plain`); a failed proof costs a
    /// scan, a successful one is remembered.
    pub fn all_plain(&self) -> bool {
        if !self.plain.get() {
            self.plain.set(self.iter().all(is_plain));
        }
        self.plain.get()
    }

    /// Whether every element is flat (see `flat`); memoized like [`Self::all_plain`].
    pub fn all_flat(&self) -> bool {
        if !self.flat.get() && self.iter().all(is_flat) {
            self.flat.set(true);
            self.plain.set(true);
        }
        self.flat.get()
    }

    /// The remembered proof that every element is plain (no scan: `false` may be stale).
    #[inline]
    pub fn known_plain(&self) -> bool {
        self.plain.get()
    }

    /// A copy of plain elements `start..end`. A known flat run takes one `memcpy`.
    pub fn copy_flat(&self, start: usize, end: usize) -> Self {
        let run = &self[start..end];
        if self.lent != 0 {
            return Self::joined(&[self.part(start..end)]);
        }
        let mut p = Self::with_capacity(run.len());
        p.append_run::<false>(run, self.flat.get());
        p
    }

    /// Clone a dense slice. Do not scan outside the slice to classify the source, or
    /// classify the same handles again after finding the first one.
    pub fn copy_plain(&self, start: usize, end: usize) -> Option<Self> {
        if self.is_none() {
            return None;
        }
        let run = self.get(start..end)?;
        let copy = if self.plain.get() {
            self.copy_flat(start, end)
        } else {
            let mut copy = Self::with_capacity(run.len());
            if !copy.append_run::<true>(run, false) {
                return None;
            }
            copy
        };
        if run.len() == self.len as usize {
            self.plain.set(true);
            self.flat.set(copy.flat.get());
        }
        Some(copy)
    }

    /// Copies of the elements of `parts`, which have no holes, one part behind the other. They are borrowed where a long
    /// part has borrowed ones.
    pub fn joined(parts: &[Part<'_, E>]) -> Self {
        let count = parts.iter().map(|part| part.run.len()).sum();
        if parts.iter().any(Part::lends) {
            if let Some(all) = Self::borrowed(count, parts) {
                return all;
            }
        }
        let mut all = Self::with_capacity(count);
        for part in parts {
            all.append_run::<false>(part.run, part.of.is_some_and(|of| of.flat.get()));
        }
        all
    }

    /// `facts` are of all elements.
    #[inline(always)]
    pub(super) fn know(&self, facts: Facts) {
        self.plain.set(facts.plain);
        self.flat.set(facts.flat);
    }

    /// The elements that have to be dropped, when that is all there is to do for the vector to go.
    #[inline(always)]
    pub(super) fn held_in_box(&self) -> Option<&[E]> {
        if self.ptr.is_null() {
            return Some(&[]);
        }
        if !self.inline || self.lent != 0 {
            return None;
        }
        // SAFETY: `len` elements are there.
        Some(if self.flat.get() { &[] } else { unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) } })
    }

    /// Where the elements are that are not in the box of their owner.
    #[inline(always)]
    pub fn elsewhere(&self) -> Option<*const E> {
        (!self.inline && !self.ptr.is_null()).then_some(self.ptr.cast_const())
    }

    /// Record `p`'s effect on the proofs as it joins the elements.
    #[inline]
    fn note(&self, p: &E) {
        let plain = !p.is_hole();
        self.plain.set(self.plain.get() & plain);
        self.flat.set(self.flat.get() & plain & !p.needs_drop());
    }

    /// Element `n` for a value-only write (`set_value` of a non-hole): keeps the `plain` proof
    /// (the value may become a handle: `flat` is dropped).
    #[inline]
    pub fn get_value_mut(&mut self, n: usize) -> Option<&mut E> {
        if n < self.len as usize {
            self.settle();
            self.flat.set(false);
            Some(unsafe { &mut *self.ptr.add(n) })
        } else {
            None
        }
    }

    /// Shrink a heap buffer (and any front slack) to the live run. In-box and absent storage is
    /// left alone. Returns the bytes given back.
    pub fn release_slack(&mut self) -> usize {
        if self.ptr.is_null() || self.inline || self.lent != 0 {
            return 0;
        }
        let _mem = lumen_common::memcat::enter_if_generic(lumen_common::memcat::CategoryTag::ARRAYS);
        let slack = (self.cap - self.len + self.head) as usize * std::mem::size_of::<E>();
        if slack == 0 {
            return 0;
        }
        self.with_vec(0, |v| v.shrink_to_fit());
        slack
    }

    /// The bytes of its own buffer.
    pub fn buffer_bytes(&self) -> usize {
        if self.inline { 0 } else { (self.cap + self.head) as usize * std::mem::size_of::<E>() }
    }

    /// Run `f` on the buffer as a `Vec` of capacity at least `min_cap` (for operations that
    /// may reallocate).
    fn with_vec<R>(&mut self, min_cap: usize, f: impl FnOnce(&mut Vec<E>) -> R) -> R {
        let (plain, flat) = (self.plain.get(), self.flat.get());
        let taken = std::mem::take(self);
        let mut v = taken.into_vec(min_cap);
        let r = f(&mut v);
        *self = Self::from(v);
        self.plain.set(plain);
        self.flat.set(flat);
        r
    }

    /// Ensure room for `extra` more elements at the back. A buffer with front slack is
    /// compacted first, and then grown so that at least `len` slots stay free: a queue that
    /// shifts and pushes in turn pays for one move per `len` operations. Growth doubles: growing
    /// by half (V8, QuickJS) leaves less slack, but measured a higher peak RSS for large arrays
    /// here — more reallocations, fewer of them extended in place by the system allocator.
    #[inline(never)]
    pub fn reserve(&mut self, extra: usize) {
        self.settle();
        let (len, cap) = (self.len as usize, self.cap as usize);
        if cap - len >= extra {
            return;
        }
        let want = if self.head != 0 {
            extra.max(len)
        } else {
            extra
        };
        let total = cap + self.head as usize;
        if !self.inline && total - len >= want {
            self.with_vec(0, |_| ());
            return;
        }
        // What outgrows the first few is likely to become longer still.
        let new_cap = (len + want).max(total * 2).max(if total < 4 { 4 } else { 16 });
        let _mem = lumen_common::memcat::enter_if_generic(lumen_common::memcat::CategoryTag::ARRAYS);
        self.with_vec(new_cap, |v| v.reserve_exact(new_cap - v.len()));
    }

    #[inline]
    pub fn push(&mut self, mut p: E) {
        if self.len >= self.cap {
            match self.push_lent(p) {
                Some(back) => p = back,
                None => return,
            }
            self.reserve(1);
        }
        self.note(&p);
        unsafe { self.ptr.add(self.len as usize).write(p) };
        self.len += 1;
    }

    pub fn pop(&mut self) -> Option<E> {
        if self.len == 0 {
            return None;
        }
        if self.lent != 0 {
            if self.change() {
                self.len -= 1;
                // SAFETY: this element was live, and an owner still has it.
                return Some(unsafe { (*self.ptr.add(self.len as usize)).clone() });
            }
            self.settle();
        }
        self.len -= 1;
        Some(unsafe { self.ptr.add(self.len as usize).read() })
    }

    /// Remove and return the first element: O(1), the slot becomes front slack.
    pub fn pop_front(&mut self) -> Option<E> {
        if self.len == 0 {
            return None;
        }
        self.settle();
        let p = unsafe { self.ptr.read() };
        self.skip_front(1);
        Some(p)
    }

    /// The first `n` slots have been moved out. Leave their space for a later prepend.
    fn skip_front(&mut self, n: u32) {
        debug_assert!(n <= self.len);
        self.ptr = unsafe { self.ptr.add(n as usize) };
        self.len -= n;
        self.cap -= n;
        self.head += n;
        // Give most of a drained front back once it dwarfs what is live.
        if !self.inline && self.head >= 64 && self.head > self.len.saturating_mul(4) {
            self.with_vec(0, |v| v.shrink_to(v.len() * 2));
        }
    }

    /// Insert `items` before the first element, in order. Uses front slack when there is
    /// enough, else moves the run once into a buffer with `len` slots of new front slack.
    pub fn prepend(&mut self, items: impl ExactSizeIterator<Item = E>) {
        let n = items.len();
        if n == 0 {
            return;
        }
        self.settle();
        if (self.head as usize) < n {
            let slack = n.max(self.len as usize).max(4);
            let mut fresh: Vec<E> = Vec::with_capacity(slack + self.cap as usize);
            let base = fresh.as_mut_ptr();
            let old = std::mem::take(self);
            let (len, plain, flat) = (old.len as usize, old.plain.get(), old.flat.get());
            let mut old = old.into_vec(0);
            unsafe {
                std::ptr::copy_nonoverlapping(old.as_ptr(), base.add(slack), len);
                old.set_len(0);
            }
            drop(old);
            let fresh = ManuallyDrop::new(fresh);
            *self = Self {
                ptr: unsafe { base.add(slack) },
                len: u32_len(len),
                cap: u32_len(fresh.capacity()) - slack as u32,
                head: slack as u32,
                plain: Cell::new(plain),
                flat: Cell::new(flat),
                inline: false,
                lent: 0,
            };
        }
        unsafe {
            let start = self.ptr.sub(n);
            for (k, p) in items.take(n).enumerate() {
                self.note(&p);
                start.add(k).write(p);
            }
            self.ptr = start;
        }
        let n = n as u32;
        self.len += n;
        self.cap += n;
        self.head -= n;
    }

    /// Replace `del` elements at `start` with `items`, returning the removed ones. At the front
    /// this is slack bookkeeping; elsewhere one move of the tail.
    pub fn splice(
        &mut self,
        start: usize,
        del: usize,
        items: impl ExactSizeIterator<Item = E>,
    ) -> Vec<E> {
        let mut removed = Self::default();
        self.splice_into(start, del, items, &mut removed);
        removed.into_vec(0)
    }

    /// As [`Self::splice`], moving the removed slots straight into an empty packed result.
    /// Only external buffers can change owners. In-box slots must stay with their box.
    pub fn splice_into(
        &mut self,
        start: usize,
        del: usize,
        items: impl ExactSizeIterator<Item = E>,
        removed: &mut Self,
    ) {
        let len = self.len as usize;
        assert!(start <= len && del <= len - start);
        assert!(!removed.is_none() && removed.len == 0 && removed.lent == 0);
        if del == len && del != 0 && !self.inline && !removed.inline {
            std::mem::swap(self, removed);
            self.extend(items);
            return;
        }
        if del > removed.cap as usize {
            *removed = Self::with_capacity(del);
        }
        let Some(items) = self.exchange(start, del, items, removed) else { return };
        self.settle();
        if start == 0 && del == 0 {
            self.prepend(items);
            return;
        }
        let n = items.len();
        if start != 0 && n > del {
            self.reserve(n - del);
        }
        let mut there = 0;
        // SAFETY: the removed slots are live and fit in the distinct destination. Give them
        // up before inserting anything. A prefix leaves slack, a middle gap moves the tail.
        unsafe {
            let at = self.ptr.add(start);
            std::ptr::copy_nonoverlapping(at, removed.ptr, del);
            removed.len = del as u32;
            removed.plain.set(self.plain.get());
            removed.flat.set(self.flat.get());
            if start == 0 {
                self.skip_front(del as u32);
                self.prepend(items);
                return;
            }
            self.len = start as u32;
            if n != del {
                std::ptr::copy(at.add(del), at.add(n), len - start - del);
            }
            for p in items.take(n) {
                self.note(&p);
                at.add(there).write(p);
                there += 1;
            }
        }
        assert_eq!(there, n, "an iterator of another length than it says");
        self.len = (len - del + n) as u32;
    }

    pub fn truncate(&mut self, n: usize) {
        if n >= self.len as usize {
            return;
        }
        if self.lent != 0 {
            if lent::worth(n, self.head as usize) && self.change() {
                self.len = n as u32;
                return;
            }
            self.settle();
        }
        let (tail, count) = (unsafe { self.ptr.add(n) }, self.len as usize - n);
        self.len = n as u32;
        if !self.flat.get() {
            unsafe { drop_elems(tail, count) };
        }
    }

    pub fn resize_with(&mut self, n: usize, mut f: impl FnMut() -> E) {
        if n <= self.len as usize {
            self.truncate(n);
            return;
        }
        self.reserve(n - self.len as usize);
        while (self.len as usize) < n {
            self.push(f());
        }
    }

    /// Grow to `n` elements, all new ones like `e`, which owns nothing.
    pub fn grow_with(&mut self, n: usize, e: E) {
        assert!(!e.needs_drop(), "copies of what owns something");
        let len = self.len as usize;
        if n <= len {
            return;
        }
        self.reserve(n - len);
        self.note(&e);
        // SAFETY: the reservation has room for them, and a copy of the words is a clone of such a slot.
        unsafe {
            for at in len..n {
                self.ptr.add(at).write(std::ptr::read(&e));
            }
        }
        self.len = n as u32;
    }

    /// Have `p` for element `n`, which is a hole or past the end, with holes of `hole` in front of it then.
    pub fn place(&mut self, n: usize, p: E, hole: impl FnMut() -> E) {
        let len = self.len as usize;
        if n >= len {
            self.reserve(n + 1 - len);
            self.resize_with(n, hole);
            return self.push(p);
        }
        debug_assert!(self.lent == 0);
        self.note(&p);
        // SAFETY: a live slot, and a hole owns nothing.
        unsafe {
            let at = self.ptr.add(n);
            debug_assert!((*at).is_hole());
            at.write(p);
        }
    }

    /// Append copies of `run`, which has no holes.
    pub fn extend_plain(&mut self, run: &[E]) {
        self.append_run::<false>(run, false);
    }

    /// [`PackedVec::extend_plain`] with elements that move here.
    pub fn append_plain(&mut self, mut run: Vec<E>) {
        debug_assert!(run.iter().all(is_plain));
        self.reserve(run.len());
        if self.flat.get() && run.iter().any(E::needs_drop) {
            self.flat.set(false);
        }
        // SAFETY: there is room for all of them, and the vector they are from forgets them.
        unsafe {
            std::ptr::copy_nonoverlapping(run.as_ptr(), self.ptr.add(self.len as usize), run.len());
            self.len += run.len() as u32;
            run.set_len(0);
        }
    }

    /// Once the first handle is found the result cannot be flat. Copy the prefix in bulk
    /// (the entire run for numbers). With CHECK, stop before a hole and leave the
    /// partially initialized copy to its caller to drop.
    #[inline]
    fn append_run<const CHECK: bool>(&mut self, run: &[E], known_flat: bool) -> bool {
        debug_assert!(CHECK || run.iter().all(is_plain));
        if run.is_empty() {
            return true;
        }
        self.settle();
        if run.len() > (self.cap - self.len) as usize {
            self.reserve(run.len());
        }
        let prefix = if known_flat {
            run.len()
        } else {
            run.iter().position(|p| p.needs_drop() || CHECK && p.is_hole()).unwrap_or(run.len())
        };
        if prefix != 0 {
            // SAFETY: the source borrows a different buffer, the destination has room, and
            // DenseSlot guarantees that words without handles can be cloned bitwise.
            unsafe { std::ptr::copy_nonoverlapping(run.as_ptr(), self.ptr.add(self.len as usize), prefix) };
            self.len += prefix as u32;
        }
        if prefix < run.len() {
            self.flat.set(false);
            // Publish the new length once, including on an unwind from Clone.
            struct Added<'a> {
                len: &'a mut u32,
                n: usize,
            }
            impl Drop for Added<'_> {
                fn drop(&mut self) {
                    *self.len += self.n as u32;
                }
            }
            let to = self.ptr.wrapping_add(self.len as usize);
            let mut added = Added { len: &mut self.len, n: 0 };
            let mut write = |p: &E| {
                // SAFETY: one write for each remaining slot in the reservation.
                unsafe { to.add(added.n).write(p.clone()) };
                added.n += 1;
            };
            // For a run of references of one kind the tag test selects a single
            // inlined retain. At the first other word finish with the general loop.
            let mut rest = &run[prefix..];
            while let Some((p, tail)) = rest.split_first() {
                if !p.common_handle() || CHECK && p.is_hole() {
                    break;
                }
                write(p);
                rest = tail;
            }
            for p in rest {
                if CHECK && p.is_hole() {
                    return false;
                }
                write(p);
            }
        }
        true
    }

    pub fn extend(&mut self, items: impl Iterator<Item = E>) {
        self.reserve(items.size_hint().0);
        for p in items {
            self.push(p);
        }
    }
}

/// Elements that a new vector gets copies of, see [`PackedVec::joined`].
pub struct Part<'a, E: DenseSlot> {
    of: Option<&'a PackedVec<E>>,
    run: &'a [E],
}

impl<E: DenseSlot> Copy for Part<'_, E> {}

impl<E: DenseSlot> Clone for Part<'_, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, E: DenseSlot> From<&'a [E]> for Part<'a, E> {
    fn from(run: &'a [E]) -> Self {
        Part { of: None, run }
    }
}

impl<E: DenseSlot> Part<'_, E> {
    #[inline]
    pub fn len(&self) -> usize {
        self.run.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.run.is_empty()
    }

    #[inline]
    pub fn run(&self) -> &[E] {
        self.run
    }

    #[inline]
    fn lends(&self) -> bool {
        self.of.is_some_and(|of| of.lent != 0 && lent::worth(self.run.len(), of.len as usize))
    }
}

/// Borrowed elements, which are never holes.
impl<E: DenseSlot> PackedVec<E> {
    /// The elements of `range`, as a part of a copy.
    #[inline]
    pub fn part(&self, range: Range<usize>) -> Part<'_, E> {
        Part { of: Some(self), run: &self[range] }
    }

    #[inline]
    pub fn is_lent(&self) -> bool {
        self.lent != 0
    }

    /// The remembered proof that no element holds a handle (no scan: `false` may be stale).
    #[inline]
    pub fn known_flat(&self) -> bool {
        self.flat.get()
    }

    /// Have the elements borrowed, so that copies can share their owner, where that is worth it. Whether they are.
    pub fn lend(&mut self) -> bool {
        if self.lent != 0 {
            return true;
        }
        let n = self.len as usize;
        if self.inline || n < lent::LEAST || !self.all_plain() || self.all_flat() {
            return false;
        }
        let mut all = Self::borrowing(n);
        // SAFETY: there is room for as many, and what has them now will keep them.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr, all.ptr, n) };
        all.len = self.len;
        all.flat.set(false);
        match E::keep(std::mem::replace(self, all)) {
            Ok(owner) => {
                // SAFETY: the first place for an owner, where a hole is.
                unsafe { self.ptr.add(self.head as usize).write(owner) };
                self.lent |= WHOLE;
                true
            }
            Err(own) => {
                *self = own;
                false
            }
        }
    }

    /// No elements yet, with room for `count` that something else owns and for a few more.
    fn borrowing(count: usize) -> Self {
        let mut all = Self::with_capacity(count + 2 * OWNERS);
        all.head = all.cap - OWNERS as u32;
        all.cap = 0;
        all.lent = LENT;
        for i in 0..OWNERS {
            // SAFETY: there is room for so many behind the capacity.
            unsafe { all.ptr.add(all.head as usize + i).write(E::hole()) };
        }
        all
    }

    /// [`PackedVec::joined`] with owners of the parts. None where they have to be counted.
    fn borrowed(count: usize, parts: &[Part<'_, E>]) -> Option<Self> {
        let mut all = Self::borrowing(count);
        for part in parts {
            let owns = match part.of {
                Some(of) if of.lent != 0 => {
                    of.owners().iter().filter(|owner| !owner.is_hole()).all(|owner| all.own(owner.clone()))
                }
                Some(of) if of.flat.get() => true,
                _ if part.run.iter().all(is_flat) => true,
                _ => match part.run {
                    [one] => all.own(one.clone()),
                    run => {
                        let mut few = Self::with_capacity(run.len());
                        few.append_run::<false>(run, false);
                        E::keep(few).is_ok_and(|owner| all.own(owner))
                    }
                },
            };
            if !owns {
                return None;
            }
            // SAFETY: there is room for the elements of all parts. An owner has their counts.
            unsafe { std::ptr::copy_nonoverlapping(part.run.as_ptr(), all.ptr.add(all.len as usize), part.run.len()) };
            all.len += part.run.len() as u32;
        }
        let kept = all.owners().iter().map(E::keeps).fold(0, usize::saturating_add);
        if kept / KEPT > count {
            return None;
        }
        all.flat.set(false);
        if let [Part { of: Some(of), run }] = parts {
            if run.len() == of.len as usize {
                all.lent |= of.lent & WHOLE;
            }
        }
        Some(all)
    }

    /// What the elements are borrowed from, a hole for nothing.
    fn owners(&self) -> &[E] {
        if self.lent == 0 {
            return &[];
        }
        // SAFETY: they are there as long as the elements are borrowed.
        unsafe { std::slice::from_raw_parts(self.ptr.add(self.head as usize), OWNERS) }
    }

    /// The slots that have counts of their own here: the elements, or what those are borrowed from.
    #[inline(always)]
    pub fn owned(&self) -> &[E] {
        if self.lent != 0 { self.owners() } else { self }
    }

    fn place_of(&self, owner: &E) -> Place {
        lent::place(self.owners(), |o| o.same(owner), E::is_hole)
    }

    /// Have `owner` be one of the owners. False when there is no room for one more.
    fn own(&mut self, owner: E) -> bool {
        match self.place_of(&owner) {
            Place::There => true,
            Place::Full => false,
            Place::At(i) => {
                // SAFETY: as in `owners`. A hole is there.
                unsafe { self.ptr.add(self.head as usize + i).write(owner) };
                true
            }
        }
    }

    /// Have ordinary elements, which nothing counts yet, and nothing behind them.
    fn unlend(&mut self) -> [E; OWNERS] {
        // SAFETY: as in `owners`. They are read once, and are spare room from here on.
        let owners = unsafe { self.ptr.add(self.head as usize).cast::<[E; OWNERS]>().read() };
        self.cap = self.head + OWNERS as u32;
        self.head = 0;
        self.lent = 0;
        owners
    }

    /// Have the counts of all elements here.
    #[inline(always)]
    fn settle(&mut self) {
        if self.lent != 0 {
            self.count_all();
        }
    }

    #[cold]
    #[inline(never)]
    fn count_all(&mut self) {
        let whole = self.lent & WHOLE != 0;
        let mut owners = self.unlend();
        // Where nothing else borrows from the owner that has the same elements, its counts are the ones of these.
        let given = whole && owners[0].kept_alone().is_some_and(|all| {
            debug_assert!(all.len == self.len && all.lent == 0);
            all.len = 0;
            true
        });
        if !given {
            self.iter().for_each(|p| std::mem::forget(p.clone()));
        }
    }

    /// Note one more change of borrowed elements. False when it is time to count them.
    fn change(&mut self) -> bool {
        if self.lent & !(LENT | WHOLE) == CHANGES {
            return false;
        }
        self.lent = (self.lent & !WHOLE) + 1;
        true
    }

    /// What will own `p` as a borrowed element. None when that takes a count of all of them.
    fn accept(&mut self, p: &E) -> Option<Place> {
        if p.is_hole() {
            return None;
        }
        let place = if p.needs_drop() { self.place_of(p) } else { Place::There };
        (place != Place::Full && self.change()).then_some(place)
    }

    /// Write the borrowed element `n`, which `place` says the owner of.
    ///
    /// # Safety
    /// `n` is within the capacity, and no element or one that is borrowed is there.
    unsafe fn write_lent(&mut self, n: usize, p: E, place: Place) {
        self.note(&p);
        std::ptr::copy_nonoverlapping(&p, self.ptr.add(n), 1);
        if let Place::At(i) = place {
            self.ptr.add(self.head as usize + i).write(p);
        }
    }

    /// Append `p` to borrowed elements, or give it back.
    #[cold]
    #[inline(never)]
    fn push_lent(&mut self, p: E) -> Option<E> {
        if self.lent == 0 || self.len >= self.head {
            return Some(p);
        }
        let Some(place) = self.accept(&p) else { return Some(p) };
        // SAFETY: within the capacity.
        unsafe { self.write_lent(self.len as usize, p, place) };
        self.len += 1;
        None
    }

    /// Have `p` for element `n`, which is there, and give back what that was.
    #[inline]
    pub fn replace(&mut self, n: usize, p: E) -> E {
        assert!(n < self.len as usize);
        if self.lent != 0 {
            if let Some(place) = self.accept(&p) {
                let old = self[n].clone();
                // SAFETY: a borrowed element is there.
                unsafe { self.write_lent(n, p, place) };
                return old;
            }
            self.settle();
        }
        self.note(&p);
        // SAFETY: a live slot.
        unsafe { std::mem::replace(&mut *self.ptr.add(n), p) }
    }

    /// [`Self::splice_into`] without a count of all elements where they are borrowed. Gives `items` back, and nothing has
    /// changed, where that is not possible or they are not borrowed.
    #[inline]
    fn exchange<I: ExactSizeIterator<Item = E>>(&mut self, start: usize, del: usize, items: I, removed: &mut Self) -> Option<I> {
        if self.lent == 0 {
            return Some(items);
        }
        let (len, room, n) = (self.len as usize, self.head as usize, items.len());
        let after = len - del + n;
        let free = self.owners().iter().filter(|o| o.is_hole()).count();
        if n > free || after > room || !lent::worth(after, room) || !self.change() {
            return Some(items);
        }
        self[start..start + del].iter().for_each(|p| removed.push(p.clone()));
        let mut there = 0;
        // SAFETY: all of it is within the capacity. Nothing here has a count, so the elements are only bits until they
        // are written and counted as such.
        unsafe {
            let at = self.ptr.add(start);
            std::ptr::copy(at.add(del), at.add(n), len - start - del);
            self.len = start as u32;
            for p in items.take(n) {
                let place = if p.needs_drop() { self.place_of(&p) } else { Place::There };
                self.write_lent(start + there, p, place);
                there += 1;
            }
        }
        assert_eq!(there, n, "an iterator of another length than it says");
        self.len = after as u32;
        if !self.plain.get() {
            self.settle();
        }
        None
    }
}

impl<E: DenseSlot> From<Vec<E>> for PackedVec<E> {
    fn from(v: Vec<E>) -> Self {
        lumen_common::memcat::retag_vec(&v, lumen_common::memcat::CategoryTag::ARRAYS);
        let mut v = ManuallyDrop::new(v);
        PackedVec {
            ptr: v.as_mut_ptr(),
            len: u32_len(v.len()),
            cap: u32_len(v.capacity()),
            head: 0,
            // Unknown until proved (a scan on first need), except for nothing at all.
            plain: Cell::new(v.is_empty()),
            flat: Cell::new(v.is_empty()),
            inline: false,
            lent: 0,
        }
    }
}

impl<E: DenseSlot> Default for PackedVec<E> {
    fn default() -> Self {
        Self::from(Vec::new())
    }
}

impl<E: DenseSlot> Clone for PackedVec<E> {
    /// A copy is always a heap buffer (in-box slots belong to their box).
    fn clone(&self) -> Self {
        if self.is_none() {
            return Self::NONE;
        }
        if self.flat.get() {
            return self.copy_flat(0, self.len as usize);
        }
        if self.plain.get() {
            return Self::joined(&[self.part(0..self.len as usize)]);
        }
        Self::from(self.to_vec())
    }
}

impl<E: DenseSlot> Drop for PackedVec<E> {
    fn drop(&mut self) {
        if self.ptr.is_null() {
            return;
        }
        if self.lent != 0 {
            self.len = 0;
            drop(self.unlend());
        }
        unsafe {
            if !self.flat.get() {
                drop_elems(self.ptr, self.len as usize);
            }
            if !self.inline {
                let base = self.ptr.sub(self.head as usize);
                drop(Vec::from_raw_parts(
                    base,
                    0,
                    (self.cap + self.head) as usize,
                ));
            }
        }
    }
}

impl<E: DenseSlot> std::ops::Deref for PackedVec<E> {
    type Target = [E];
    #[inline]
    fn deref(&self) -> &[E] {
        debug_assert!(!self.ptr.is_null());
        unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) }
    }
}

impl<E: DenseSlot> std::ops::DerefMut for PackedVec<E> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [E] {
        debug_assert!(!self.ptr.is_null());
        self.settle();
        self.plain.set(false);
        self.flat.set(false);
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len as usize) }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::rc::Rc;

    #[derive(Clone)]
    pub(crate) enum Slot {
        Hole,
        Num(f64),
        Obj(Rc<()>),
        List(Rc<PackedVec<Slot>>),
    }

    pub(crate) enum Val {
        Hole,
        Num(f64),
        Obj(Rc<()>),
    }

    unsafe impl DenseSlot for Slot {
        type Value = Val;
        fn pack(v: Val) -> Self {
            match v {
                Val::Hole => Slot::Hole,
                Val::Num(f) => Slot::Num(f),
                Val::Obj(o) => Slot::Obj(o),
            }
        }
        fn is_hole(&self) -> bool {
            matches!(self, Slot::Hole)
        }
        fn needs_drop(&self) -> bool {
            matches!(self, Slot::Obj(_) | Slot::List(_))
        }
        fn hole() -> Self {
            Slot::Hole
        }
        fn same(&self, other: &Self) -> bool {
            match (self, other) {
                (Slot::Hole, Slot::Hole) => true,
                (Slot::Num(a), Slot::Num(b)) => a.to_bits() == b.to_bits(),
                (Slot::Obj(a), Slot::Obj(b)) => Rc::ptr_eq(a, b),
                (Slot::List(a), Slot::List(b)) => Rc::ptr_eq(a, b),
                _ => false,
            }
        }
        fn keep(elements: PackedVec<Self>) -> Result<Self, PackedVec<Self>> {
            Ok(Slot::List(Rc::new(elements)))
        }
        fn kept_alone(&mut self) -> Option<&mut PackedVec<Self>> {
            let Slot::List(list) = self else { return None };
            Rc::get_mut(list)
        }
        fn keeps(&self) -> usize {
            if let Slot::List(list) = self { list.len() } else { 0 }
        }
    }

    impl Slot {
        fn as_num(&self) -> Option<f64> {
            match self {
                Slot::Num(f) => Some(*f),
                _ => None,
            }
        }
    }

    fn nums(p: &PackedVec<Slot>) -> Vec<f64> {
        p.iter().map(|p| p.as_num().unwrap_or(f64::NAN)).collect()
    }
    fn prop(n: f64) -> Slot {
        Slot::Num(n)
    }
    fn copies(runs: &[&[Slot]]) -> PackedVec<Slot> {
        PackedVec::joined(&runs.iter().map(|&run| run.into()).collect::<Vec<_>>())
    }

    #[test]
    fn queue_and_deque_operations() {
        let mut p = PackedVec::default();
        for k in 0..10 {
            p.push(prop(k as f64));
        }
        for k in 0..10_000 {
            assert!(p.pop_front().is_some());
            p.push(prop((k + 10) as f64));
        }
        assert_eq!(
            nums(&p),
            (10_000..10_010).map(|k| k as f64).collect::<Vec<_>>()
        );
        p.prepend([prop(-2.0), prop(-1.0)].into_iter());
        assert_eq!(nums(&p)[..3], [-2.0, -1.0, 10_000.0]);
        for k in 0..1000 {
            p.prepend(std::iter::once(prop(-(k as f64) - 3.0)));
        }
        assert_eq!(p.len(), 1012);
        assert_eq!(nums(&p)[0], -1002.0);
        p.truncate(5);
        let q = p.clone();
        assert_eq!(nums(&q), nums(&p));
        while p.pop_front().is_some() {}
        assert!(p.is_empty());
        p.resize_with(3, || prop(7.0));
        assert_eq!(nums(&p), [7.0, 7.0, 7.0]);
        p.grow_with(2, prop(8.0));
        p.grow_with(5, prop(8.0));
        assert_eq!(nums(&p), [7.0, 7.0, 7.0, 8.0, 8.0]);
    }

    #[test]
    fn inline_slots_spill_on_growth() {
        let mut slots = [const { std::mem::MaybeUninit::<Slot>::uninit() }; 4];
        let buf = slots.as_mut_ptr().cast::<Slot>();
        let mut p = unsafe { PackedVec::inline_raw(buf, 0, 4) };
        for k in 0..3 {
            p.push(prop(k as f64));
        }
        assert!(p.inline && p.ptr == buf);
        assert!(p.pop_front().is_some_and(|p| p.as_num() == Some(0.0)));
        p.prepend(std::iter::once(prop(-1.0)));
        assert!(p.inline);
        for k in 3..12 {
            p.push(prop(k as f64));
        }
        assert!(!p.inline);
        assert_eq!(
            nums(&p),
            [
                -1.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0
            ]
        );
        let mut q = unsafe { PackedVec::inline_raw(buf, 0, 4) };
        q.push(prop(1.0));
        q.prepend([prop(-3.0), prop(-2.0)].into_iter());
        assert!(!q.inline);
        assert_eq!(nums(&q), [-3.0, -2.0, 1.0]);
    }

    #[test]
    fn runs_are_appended_as_copies() {
        let o = Rc::new(());
        let mut p = PackedVec::default();
        p.extend_plain(&[]);
        assert!(p.is_empty() && p.all_flat());
        p.extend_plain(&[prop(1.0), prop(2.0)]);
        assert!(p.flat.get() && p.known_plain());
        let run: Vec<Slot> = (0..40).map(|k| if k % 2 == 0 { Slot::Obj(o.clone()) } else { prop(k as f64) }).collect();
        p.extend_plain(&run);
        assert!(p.known_plain() && !p.all_flat());
        assert_eq!((p.len(), Rc::strong_count(&o)), (42, 41));
        assert_eq!(p[3].as_num(), Some(1.0));
        drop(run);
        assert_eq!(Rc::strong_count(&o), 21);
        // A hole stays known.
        p.push(Slot::Hole);
        p.extend_plain(&[prop(3.0)]);
        assert!(!p.known_plain());
        drop(p);
        assert_eq!(Rc::strong_count(&o), 1);
    }

    #[test]
    fn plain_copies_split_at_the_first_handle() {
        let o = Rc::new(());
        let numbers: Vec<Slot> = (0..128).map(|k| prop(k as f64)).collect();
        let mut p = copies(&[&numbers, &numbers[4..]]);
        assert!(p.flat.get() && p.known_plain());
        assert_eq!((p.len(), p[128].as_num()), (252, Some(4.0)));
        assert_eq!(p.pop_front().unwrap().as_num(), Some(0.0));
        let mut mixed = numbers.clone();
        mixed[91] = Slot::Obj(o.clone());
        mixed[127] = Slot::Obj(o.clone());
        p.extend_plain(&mixed);
        assert!(p.known_plain() && !p.flat.get());
        assert_eq!((p.len(), Rc::strong_count(&o)), (379, 5));
        assert_eq!((p[251].as_num(), p[341].as_num(), p[343].as_num()), (Some(0.0), Some(90.0), Some(92.0)));
        p.extend_plain(&numbers);
        assert!(!p.flat.get());
        drop(mixed);
        assert_eq!(Rc::strong_count(&o), 3);
        drop(p);
        assert_eq!(Rc::strong_count(&o), 1);
    }

    #[test]
    fn copying_a_slice_proves_only_the_requested_range() {
        let o = Rc::new(());
        let p = PackedVec::from(vec![Slot::Hole, Slot::Obj(o.clone()), prop(3.0), Slot::Hole]);
        assert!(p.copy_plain(0, 3).is_none());
        assert!(p.copy_plain(1, 4).is_none());
        assert!(p.copy_plain(3, 5).is_none());
        let copy = p.copy_plain(1, 3).unwrap();
        assert!(!p.known_plain() && copy.known_plain() && !copy.flat.get());
        assert_eq!(Rc::strong_count(&o), 3);
        assert!(p.copy_plain(2, 3).unwrap().flat.get());
        drop(copy);
        assert_eq!(Rc::strong_count(&o), 2);
        let full = PackedVec::from(vec![prop(1.0), prop(2.0)]);
        assert!(full.copy_plain(0, 2).unwrap().flat.get());
        assert!(full.known_plain() && full.flat.get());
    }

    #[test]
    fn copies_of_runs_know_what_they_hold() {
        let o = Rc::new(());
        let (numbers, mixed) = ([prop(1.0), prop(2.0)], [Slot::Obj(o.clone()), prop(3.0), Slot::Obj(o.clone())]);
        let none = copies(&[]);
        assert!(none.is_empty() && !none.is_none() && none.flat.get());
        let flat = copies(&[&numbers, &[], &numbers]);
        assert!(flat.flat.get() && flat.known_plain());
        assert_eq!(nums(&flat), [1.0, 2.0, 1.0, 2.0]);
        let all = copies(&[&mixed, &numbers]);
        assert!(all.known_plain() && !all.flat.get());
        assert_eq!((all.len(), all[1].as_num(), Rc::strong_count(&o)), (5, Some(3.0), 5));
        let again = all.clone();
        assert!(again.known_plain() && !again.flat.get() && Rc::strong_count(&o) == 7);
        drop((all, again));
        assert_eq!(Rc::strong_count(&o), 3);
    }

    #[test]
    fn long_copies_borrow_until_they_change_too_much() {
        let o: Vec<_> = (0..100).map(|_| Rc::new(())).collect();
        let counts = || (Rc::strong_count(&o[0]), Rc::strong_count(&o[50]), Rc::strong_count(&o[99]));
        let mut all = PackedVec::from(o.iter().cloned().map(Slot::Obj).collect::<Vec<_>>());
        assert_eq!(all.part(0..100).len(), 100);
        let counted = all.clone();
        assert!(counted.lent == 0 && counts() == (3, 3, 3));
        drop(counted);
        // Too few elements for it, or none that has a count.
        assert!(!PackedVec::from(o[..10].iter().cloned().map(Slot::Obj).collect::<Vec<_>>()).lend());
        assert!(!PackedVec::from((0..100).map(|k| prop(k as f64)).collect::<Vec<_>>()).lend());

        assert!(all.lend() && all.lend() && counts() == (2, 2, 2));
        let mut copy = all.copy_plain(0, 100).unwrap();
        let part = all.copy_plain(1, 71).unwrap();
        assert!(copy.lent == LENT | WHOLE && part.lent == LENT && copy.cap == 0);
        assert!((copy.len(), part.len()) == (100, 70) && counts() == (2, 2, 2));
        assert!(all.copy_plain(0, 20).unwrap().lent == 0);
        drop((all, part));
        assert_eq!(counts(), (2, 2, 2));

        // One owner is left: its counts are those of the elements that are the same ones.
        let mut same = copy.clone();
        drop(copy);
        same[0] = prop(1.0);
        assert!(same.lent == 0 && counts() == (1, 2, 2));
        assert!(same.lend());
        copy = same.clone();

        // A few changes need no counts. The owner keeps what they take out.
        let new = Rc::new(());
        assert!(matches!(copy.replace(50, Slot::Obj(new.clone())), Slot::Obj(old) if Rc::ptr_eq(&old, &o[50])));
        copy.push(Slot::Obj(new.clone()));
        copy.push(prop(7.0));
        assert!(matches!(copy.pop(), Some(Slot::Num(n)) if n == 7.0));
        assert!(copy.lent == LENT + 4 && counts() == (1, 2, 2) && Rc::strong_count(&new) == 2);
        let removed = copy.splice(98, 2, [prop(3.0)].into_iter());
        assert!(removed.len() == 2 && copy.lent == LENT + 5 && counts() == (1, 2, 3));
        assert!((copy.len(), copy[98].as_num(), copy[99].as_num().is_none()) == (100, Some(3.0), true));
        drop(removed);
        // Another copy has the same owners.
        let again = copy.clone();
        assert!(again.lent == LENT && counts() == (1, 2, 2) && Rc::strong_count(&new) == 3);
        copy.truncate(90);
        copy.replace(1, prop(0.0));
        assert_eq!(copy.lent, LENT + CHANGES);
        copy.push(prop(2.0));
        assert!(copy.lent == 0 && counts() == (1, 2, 2) && Rc::strong_count(&new) == 3);
        assert_eq!(Rc::strong_count(&o[2]), 3);
        drop((again, copy));
        assert!(same.lent == LENT | WHOLE && Rc::strong_count(&new) == 1 && Rc::strong_count(&o[2]) == 2);
        assert_eq!(same.pop_front().unwrap().as_num(), Some(1.0));
        assert!(same.lent == 0 && Rc::strong_count(&o[2]) == 2);
        drop(same);
        assert!(o.iter().all(|o| Rc::strong_count(o) == 1));
    }

    /// Every operation on lists that borrow from each other, against ordinary vectors and with exact counts.
    #[test]
    fn borrowed_elements_are_counted_once_whatever_changes() {
        type Model = Vec<Option<usize>>;
        const HELD: usize = 40;
        let held: Vec<_> = (0..HELD).map(|_| Rc::new(())).collect();
        let slot = |v: &Option<usize>| match *v {
            None => Slot::Hole,
            Some(k) if k < HELD => Slot::Obj(held[k].clone()),
            Some(k) => prop(k as f64),
        };
        let is = |p: &Slot, v: &Option<usize>| match (p, *v) {
            (Slot::Hole, None) => true,
            (Slot::Obj(o), Some(k)) => k < HELD && Rc::ptr_eq(o, &held[k]),
            (Slot::Num(n), Some(k)) => *n == k as f64,
            _ => false,
        };
        fn count(of: &[Slot], held: &[Rc<()>], counts: &mut [usize], seen: &mut Vec<*const PackedVec<Slot>>) {
            for p in of {
                match p {
                    Slot::Obj(o) => counts[held.iter().position(|h| Rc::ptr_eq(h, o)).unwrap()] += 1,
                    Slot::List(list) if !seen.contains(&Rc::as_ptr(list)) => {
                        seen.push(Rc::as_ptr(list));
                        count(list.owned(), held, counts, seen);
                    }
                    _ => {}
                }
            }
        }
        let mut seed = 1u32;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % below.max(1)
        };
        let fresh = |random: &mut dyn FnMut(usize) -> usize| -> (PackedVec<Slot>, Model) {
            let model: Model = (0..60 + random(120)).map(|_| Some(random(HELD + 20))).collect();
            (PackedVec::from(model.iter().map(slot).collect::<Vec<_>>()), model)
        };
        let mut lists: Vec<_> = (0..4).map(|_| fresh(&mut random)).collect();
        for step in 0..20_000 {
            let (at, to, op) = (random(4), random(4), random(16));
            let one = if random(200) == 0 { None } else { Some(random(HELD + 20)) };
            let (list, model) = &mut lists[at];
            let (len, n) = (model.len(), random(model.len()));
            let mut made = None;
            match op {
                0 | 1 => {
                    list.lend();
                    made = Some((list.clone(), model.clone()));
                }
                2 => {
                    let end = n + random(len - n + 1);
                    if list.all_plain() {
                        made = list.copy_plain(n, end).map(|copy| (copy, model[n..end].to_vec()));
                    }
                }
                3 => {
                    list.push(slot(&one));
                    model.push(one);
                }
                4 => match (list.pop(), model.pop()) {
                    (None, None) => {}
                    (Some(p), Some(v)) => assert!(is(&p, &v)),
                    _ => panic!("another length"),
                },
                5 => match (list.pop_front(), (len != 0).then(|| model.remove(0))) {
                    (None, None) => {}
                    (Some(p), Some(v)) => assert!(is(&p, &v)),
                    _ => panic!("another length"),
                },
                6 | 7 if len != 0 => {
                    let old = list.replace(n, slot(&one));
                    assert!(is(&old, &std::mem::replace(&mut model[n], one)));
                }
                8 | 9 | 10 => {
                    let start = if random(4) == 0 { 0 } else { n };
                    let most = if random(8) == 0 { len + 1 } else { 6 };
                    let del = random(most).min(len - start);
                    let new: Model = (0..random(4)).map(|_| one).collect();
                    let removed = list.splice(start, del, new.iter().map(slot).collect::<Vec<_>>().into_iter());
                    let gone: Model = model.splice(start..start + del, new).collect();
                    assert!(removed.len() == gone.len() && removed.iter().zip(&gone).all(|(p, v)| is(p, v)));
                }
                11 => {
                    let new: Model = (0..random(4)).map(|_| one).collect();
                    list.prepend(new.iter().map(slot).collect::<Vec<_>>().into_iter());
                    model.splice(0..0, new);
                }
                12 => {
                    let less = len - random(9).min(len);
                    list.truncate(less);
                    model.truncate(less);
                }
                13 => {
                    list.reverse();
                    model.reverse();
                }
                14 if len != 0 => {
                    *list.get_value_mut(n).unwrap() = slot(&Some(3));
                    model[n] = Some(3);
                }
                _ => {
                    let (other, more) = &lists[to];
                    let (list, model) = &lists[at];
                    if list.all_plain() && other.all_plain() {
                        let single = [slot(&Some(n))];
                        let all = PackedVec::joined(&[list.part(0..len), single[..].into(), other.part(0..more.len() / 2)]);
                        made = Some((all, [&model[..], &[Some(n)], &more[..more.len() / 2]].concat()));
                    }
                }
            }
            if let Some(made) = made {
                lists[to] = made;
            }
            if lists[to].1.len() > 400 || lists[to].1.len() < 20 {
                lists[to] = fresh(&mut random);
            }
            let (mut counts, mut seen) = (vec![1; HELD], Vec::new());
            for (list, model) in &lists {
                assert!(list.len() == model.len() && list.iter().zip(model).all(|(p, v)| is(p, v)), "step {step}, operation {op}");
                count(list.owned(), &held, &mut counts, &mut seen);
            }
            let real: Vec<_> = held.iter().map(Rc::strong_count).collect();
            assert_eq!(real, counts, "step {step}, operation {op}");
        }
        drop(lists);
        assert!(held.iter().all(|o| Rc::strong_count(o) == 1));
    }

    #[test]
    fn joined_parts_share_their_owners() {
        let o: Vec<_> = (0..100).map(|_| Rc::new(())).collect();
        let slots = |of: std::ops::Range<usize>| o[of].iter().cloned().map(Slot::Obj).collect::<Vec<_>>();
        let (mut a, mut b) = (PackedVec::from(slots(0..100)), PackedVec::from(slots(0..80)));
        assert!(a.lend() && b.lend());
        let few = PackedVec::from(slots(0..5));
        assert_eq!(Rc::strong_count(&o[0]), 4);
        let one = [Slot::Obj(o[99].clone())];
        let numbers = [prop(1.0), prop(2.0)];
        // A few that have counts get a list of their own.
        let all = PackedVec::joined(&[a.part(0..100), one[..].into(), b.part(0..80), numbers[..].into(), few.part(0..5)]);
        assert!((all.len(), all.lent, all.owners().iter().filter(|o| !o.is_hole()).count()) == (188, LENT, 4));
        assert_eq!((Rc::strong_count(&o[0]), Rc::strong_count(&o[50]), Rc::strong_count(&o[99])), (5, 3, 4));
        assert_eq!((all[181].as_num(), all[182].as_num()), (Some(1.0), Some(2.0)));
        // A short part of long lists would keep too much.
        let small = all.copy_plain(0, 48).unwrap();
        assert_eq!((small.lent, Rc::strong_count(&o[0])), (0, 6));
        let mut part = all.copy_plain(0, 64).unwrap();
        assert_eq!((part.lent, Rc::strong_count(&o[0])), (LENT, 6));
        assert_eq!(part.copy_plain(0, 64).map(|p| p.lent), Some(LENT));
        // Holes are never borrowed, and more owners than there is room for are not kept.
        part.replace(0, Slot::Hole);
        assert!(part.lent == 0 && !part.known_plain());
        let mut long = a.clone();
        for _ in 0..OWNERS {
            long.push(Slot::Obj(Rc::new(())));
        }
        assert_eq!((long.len(), long.lent), (108, 0));
        drop((a, b, few, one, all, small, part, long));
        assert!(o.iter().all(|o| Rc::strong_count(o) == 1));
    }

    #[test]
    fn splice_hands_over_external_storage_but_keeps_inline_slots_in_their_box() {
        let o = Rc::new(());
        let mut p = PackedVec::from(vec![Slot::Obj(o.clone()); 128]);
        assert!(p.all_plain());
        let mut slots = [const { std::mem::MaybeUninit::<Slot>::uninit() }; 4];
        let buf = slots.as_mut_ptr().cast::<Slot>();
        let mut small = unsafe { PackedVec::inline_raw(buf, 0, 4) };
        p.splice_into(0, 4, std::iter::empty(), &mut small);
        assert!(small.as_ptr() == buf && small.known_plain() && !small.flat.get());
        assert_eq!((small.len(), p.len(), Rc::strong_count(&o)), (4, 124, 129));

        let first = p.as_ptr();
        let mut all = PackedVec::default();
        p.splice_into(0, 124, [prop(1.0)].into_iter(), &mut all);
        assert!(all.as_ptr() == first && all.known_plain() && !all.flat.get());
        assert_eq!((all.len(), Rc::strong_count(&o)), (124, 129));
        assert_eq!(nums(&p), [1.0]);
        drop(all);
        assert_eq!(Rc::strong_count(&o), 5);

        let mut out = PackedVec::default();
        small.splice_into(0, 4, [prop(2.0)].into_iter(), &mut out);
        assert!(small.inline && !out.inline && out.as_ptr() != buf);
        assert_eq!(nums(&small), [2.0]);
        drop(out);
        assert_eq!(Rc::strong_count(&o), 1);
    }

    #[test]
    fn splicing_moves_only_the_tail() {
        let o = Rc::new(());
        let mut p = PackedVec::default();
        p.extend((0..6).map(|k| prop(k as f64)));
        // Fewer, as many and more than were there, in the middle and at the end.
        assert_eq!(p.splice(1, 3, [prop(9.0)].into_iter()).len(), 3);
        assert_eq!(nums(&p), [0.0, 9.0, 4.0, 5.0]);
        assert_eq!(p.splice(2, 1, [Slot::Obj(o.clone())].into_iter()).len(), 1);
        assert!(!p.flat.get() && Rc::strong_count(&o) == 2);
        assert!(p.splice(4, 0, (0..40).map(|k| prop(k as f64))).is_empty());
        assert_eq!((p.len(), p[3].as_num(), p[4].as_num(), p[43].as_num()), (44, Some(5.0), Some(0.0), Some(39.0)));
        let removed = p.splice(2, 42, std::iter::empty());
        assert_eq!((removed.len(), Rc::strong_count(&o)), (42, 2));
        drop(removed);
        assert_eq!((nums(&p), Rc::strong_count(&o)), (vec![0.0, 9.0], 1));
        assert!(p.splice(2, 0, std::iter::once(Slot::Hole)).is_empty() && !p.known_plain());

        let mut slots = [const { std::mem::MaybeUninit::<Slot>::uninit() }; 4];
        let buf = slots.as_mut_ptr().cast::<Slot>();
        let mut p = unsafe { PackedVec::inline_raw(buf, 0, 4) };
        p.extend((0..3).map(|k| prop(k as f64)));
        p.splice(1, 1, [prop(7.0), prop(8.0)].into_iter());
        assert!(p.inline && nums(&p) == [0.0, 7.0, 8.0, 2.0]);
        p.splice(3, 0, [prop(5.0)].into_iter());
        assert!(!p.inline && nums(&p) == [0.0, 7.0, 8.0, 5.0, 2.0]);
        // Behind elements that were taken from the front.
        p.pop_front();
        p.splice(1, 2, [prop(1.0), prop(1.5), prop(1.75)].into_iter());
        assert_eq!(nums(&p), [7.0, 1.0, 1.5, 1.75, 2.0]);
    }

    #[test]
    fn holes_and_handles_drive_the_plain_and_flat_proofs() {
        let o = Rc::new(());
        let mut p = PackedVec::default();
        p.push(prop(1.0));
        assert!(p.all_plain() && p.all_flat());
        p.push(Slot::Hole);
        assert!(!p.known_plain() && !p.all_plain() && !p.all_flat());
        p[1] = Slot::Obj(o.clone());
        assert!(p.all_plain() && !p.all_flat());
        assert_eq!(Rc::strong_count(&o), 2);
        let q = p.clone();
        assert_eq!(Rc::strong_count(&o), 3);
        drop(q);
        p.truncate(1);
        assert_eq!(Rc::strong_count(&o), 1);
        assert!(p.all_flat());
        let copy = p.copy_flat(0, 1);
        assert_eq!(nums(&copy), [1.0]);
    }
}
