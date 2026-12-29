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
use std::cell::Cell;
use std::mem::ManuallyDrop;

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
}

#[repr(C)]
pub struct PackedVec<E: DenseSlot> {
    /// First live element; `head` slots after the allocation start. Null only in the absent
    /// state ([`Self::NONE`]) a sidecar holds while its elements are not packed.
    ptr: *mut E,
    len: u32,
    /// Capacity counted from `ptr` (the allocation holds `head + cap`).
    cap: u32,
    /// Uninitialized slots in front of `ptr`.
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
}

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
        }
    }

    pub fn with_capacity(n: usize) -> Self {
        Self::from(Vec::with_capacity(n))
    }

    /// The buffer as an ordinary vector of capacity at least `min_cap`: the live run is moved
    /// down to the allocation start, or out of in-box slots into a fresh allocation.
    pub fn into_vec(self, min_cap: usize) -> Vec<E> {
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

    /// Copies of the elements of `runs`, which have no holes, one run behind the other.
    pub fn copies_of(runs: &[&[E]]) -> Self {
        let mut all = Self::with_capacity(runs.iter().map(|run| run.len()).sum());
        runs.iter().for_each(|run| all.extend_plain(run));
        all
    }

    /// `facts` are of all elements.
    #[inline(always)]
    pub(super) fn know(&self, facts: Facts) {
        self.plain.set(facts.plain);
        self.flat.set(facts.flat);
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
            self.flat.set(false);
            Some(unsafe { &mut *self.ptr.add(n) })
        } else {
            None
        }
    }

    /// Shrink a heap buffer (and any front slack) to the live run. In-box and absent storage is
    /// left alone. Returns the bytes given back.
    pub fn release_slack(&mut self) -> usize {
        if self.ptr.is_null() || self.inline {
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
    pub fn push(&mut self, p: E) {
        if self.len == self.cap {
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
        self.len -= 1;
        Some(unsafe { self.ptr.add(self.len as usize).read() })
    }

    /// Remove and return the first element: O(1), the slot becomes front slack.
    pub fn pop_front(&mut self) -> Option<E> {
        if self.len == 0 {
            return None;
        }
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
        assert!(!removed.is_none() && removed.len == 0);
        if del == len && del != 0 && !self.inline && !removed.inline {
            std::mem::swap(self, removed);
            self.extend(items);
            return;
        }
        if del > removed.cap as usize {
            *removed = Self::with_capacity(del);
        }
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

    /// Once the first handle is found the result cannot be flat. Copy the prefix in bulk
    /// (the entire run for numbers). With CHECK, stop before a hole and leave the
    /// partially initialized copy to its caller to drop.
    #[inline]
    fn append_run<const CHECK: bool>(&mut self, run: &[E], known_flat: bool) -> bool {
        debug_assert!(CHECK || run.iter().all(is_plain));
        if run.is_empty() {
            return true;
        }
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
            return Self::copies_of(&[&**self]);
        }
        Self::from(self.to_vec())
    }
}

impl<E: DenseSlot> Drop for PackedVec<E> {
    fn drop(&mut self) {
        if self.ptr.is_null() {
            return;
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
        self.plain.set(false);
        self.flat.set(false);
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len as usize) }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::rc::Rc;

    #[derive(Clone, Debug)]
    pub(crate) enum Slot {
        Hole,
        Num(f64),
        Obj(#[allow(dead_code)] Rc<()>),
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
            matches!(self, Slot::Obj(_))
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
        let mut p = PackedVec::copies_of(&[&numbers, &numbers[4..]]);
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
        let none = PackedVec::<Slot>::copies_of(&[]);
        assert!(none.is_empty() && !none.is_none() && none.flat.get());
        let flat = PackedVec::copies_of(&[&numbers, &[], &numbers]);
        assert!(flat.flat.get() && flat.known_plain());
        assert_eq!(nums(&flat), [1.0, 2.0, 1.0, 2.0]);
        let all = PackedVec::copies_of(&[&mixed, &numbers]);
        assert!(all.known_plain() && !all.flat.get());
        assert_eq!((all.len(), all[1].as_num(), Rc::strong_count(&o)), (5, Some(3.0), 5));
        let again = all.clone();
        assert!(again.known_plain() && !again.flat.get() && Rc::strong_count(&o) == 7);
        drop((all, again));
        assert_eq!(Rc::strong_count(&o), 3);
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
