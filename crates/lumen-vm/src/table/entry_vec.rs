//! The entry vector: a 16-byte thin vector (pointer, `u32` length, `u32` capacity and flags) of
//! the values of a table. JS property maps keep their values in one.
//!
//! An [`Entry`] is a value word and a note about it (what a language says of the entry besides its
//! value). Nearly all entries have the usual note, so a vector keeps notes only once one of its
//! entries has another: the words lie one after another from `ptr` on, and the notes of a vector
//! that has any lie in the same buffer, counted back from its end. The address of a word is the
//! same with and without notes.
//!
//! Where the buffer is, by the flags in `cap`, whose low bits count the cells (of a word or a note)
//! it has:
//!
//! - None of them: a heap buffer of the vector's own, or no buffer at all.
//! - [`SHARED_FLAG`]: a refcounted block whose entries are never changed in place. The first
//!   mutable access copies them out into an owned buffer. JS closures use it: every instance of one
//!   function shares its template's entries and allocates none.
//! - [`INLINE_FLAG`]: cells trailing the owning object's own heap box, so a small object's entries
//!   need no allocation. They belong to the box, not to this vector: an inline `EntryVec` (and
//!   whatever holds it) must stay inside that object. Only object construction installs it, and
//!   nothing may move it out of a live object (it is replaced by assignment, which drops the old
//!   one in place).
//! - [`SPLIT_FLAG`]: an inline vector that got more entries than its box has cells for
//!   ([`EntryVec::reserve_beside`]). The first ones stay in the box and only the others are in a
//!   heap buffer. `ptr` points as far before that buffer as the box has cells, so word `i` is at
//!   `ptr + i` there. Such a vector has no notes. [`NEAR_BIAS`] tells which of the two an index is in.
use std::alloc::{Layout, alloc, dealloc, handle_alloc_error, realloc};
use std::cell::Cell;
use std::marker::PhantomData;
use std::mem::{ManuallyDrop, size_of};
use std::ptr::NonNull;

/// What an [`EntryVec`] keeps.
pub trait Entry: Sized {
    type Word;
    /// No larger than a word, and no more aligned.
    type Note;
    /// The note of an entry in a vector that keeps none.
    fn usual() -> Self::Note;
    fn is_usual(note: &Self::Note) -> bool;
    /// Whether there is anything to do for the note to go.
    #[inline(always)]
    fn holds(_note: &Self::Note) -> bool {
        std::mem::needs_drop::<Self::Note>()
    }
    fn parts(self) -> (Self::Word, Self::Note);
    fn of(word: Self::Word, note: Self::Note) -> Self;
}

/// Header of a shared block. The cells follow it (its size keeps them 16-byte aligned).
#[repr(C, align(16))]
struct SharedHeader {
    strong: Cell<usize>,
}

const HEADER: usize = size_of::<SharedHeader>();

#[repr(C)]
pub struct EntryVec<E: Entry> {
    ptr: NonNull<E::Word>,
    len: u32,
    cap: u32,
    of: PhantomData<E>,
}

/// `cap` bit marking split storage. The bits from [`NEAR_SHIFT`] up to [`SHARED_FLAG`] are the number
/// of cells in the box then, and those below count all of them.
pub const SPLIT_FLAG: u32 = 1 << 31;
/// `cap` bit marking inline storage.
pub const INLINE_FLAG: u32 = 1 << 30;
/// `cap` bit of a vector that keeps notes.
pub const NOTED_FLAG: u32 = 1 << 29;
/// `cap` bit marking a shared block.
pub const SHARED_FLAG: u32 = 1 << 28;
pub const NEAR_SHIFT: u32 = 24;
/// The cell count in the `cap` of storage that is not split. That of any storage is at least what the
/// bits below [`NEAR_SHIFT`] say.
pub const CELLS: u32 = SHARED_FLAG - 1;
const SPLIT_CELLS: u32 = (1 << NEAR_SHIFT) - 1;
/// Entry `i` is in the box behind a split vector, and only behind such a one, if
/// `i + NEAR_BIAS < cap >> NEAR_SHIFT`.
pub const NEAR_BIAS: u32 = SPLIT_FLAG >> NEAR_SHIFT;
/// The most entries that split storage has in the box.
pub const NEAR_MAX: usize = (SHARED_FLAG >> NEAR_SHIFT) as usize - 1;
/// The most entries of split storage.
const SPLIT_MAX: usize = 64;
/// Largest distance from an inline `EntryVec` to its storage: both live in one heap box.
const INLINE_REACH: usize = 256;

struct Probe;
impl Entry for Probe {
    type Word = u64;
    type Note = u64;
    fn usual() -> u64 { 0 }
    fn is_usual(_: &u64) -> bool { true }
    fn parts(self) -> (u64, u64) { (0, 0) }
    fn of(_: u64, _: u64) -> Probe { Probe }
}
/// Field offsets for JIT inline reads (the same for every entry).
pub const ENTRY_VEC_PTR: usize = std::mem::offset_of!(EntryVec<Probe>, ptr);
pub const ENTRY_VEC_LEN: usize = std::mem::offset_of!(EntryVec<Probe>, len);
pub const ENTRY_VEC_CAP: usize = std::mem::offset_of!(EntryVec<Probe>, cap);

impl<E: Entry> EntryVec<E> {
    const FITS: () = assert!(
        size_of::<E::Note>() <= size_of::<E::Word>()
            && align_of::<E::Note>() <= align_of::<E::Word>()
            && align_of::<E::Word>() <= align_of::<SharedHeader>()
    );

    pub const fn new() -> Self {
        let () = Self::FITS;
        Self { ptr: NonNull::dangling(), len: 0, cap: 0, of: PhantomData }
    }

    pub fn with_capacity(cap: usize) -> Self {
        let mut v = Self::new();
        if cap != 0 {
            v.resettle(cap, false);
        }
        v
    }

    fn buffer_layout(cells: usize) -> Layout {
        Layout::array::<E::Word>(cells).expect("entry vector too large")
    }

    fn shared_layout(cells: usize) -> Layout {
        Layout::from_size_align(HEADER + cells * size_of::<E::Word>(), align_of::<SharedHeader>()).expect("entry block too large")
    }

    /// A new block of memory, for entries.
    fn block(layout: Layout) -> *mut u8 {
        let _mem = lumen_common::memcat::enter_if_generic(lumen_common::memcat::CategoryTag::PROPS);
        let p = unsafe { alloc(layout) };
        if p.is_null() {
            handle_alloc_error(layout);
        }
        p
    }

    #[inline(always)]
    pub fn is_shared(&self) -> bool {
        self.cap & SHARED_FLAG != 0
    }

    #[inline(always)]
    pub fn is_inline_storage(&self) -> bool {
        self.cap & INLINE_FLAG != 0
    }

    #[inline(always)]
    fn is_split(&self) -> bool {
        self.cap & SPLIT_FLAG != 0
    }

    /// Whether an entry has, or had, another note than the usual one.
    #[inline(always)]
    pub fn is_noted(&self) -> bool {
        self.cap & NOTED_FLAG != 0
    }

    /// How many entries of split storage are in the box (0 for other storage).
    #[inline(always)]
    pub fn near_slots(&self) -> usize {
        if self.is_split() { (self.cap >> NEAR_SHIFT) as usize & NEAR_MAX } else { 0 }
    }

    /// Cells of the buffers.
    #[inline(always)]
    pub fn cells(&self) -> usize {
        (self.cap & if self.is_split() { SPLIT_CELLS } else { CELLS }) as usize
    }

    /// How many entries the buffers have room for.
    #[inline(always)]
    fn room(&self) -> usize {
        self.cells() >> self.is_noted() as u32
    }

    /// Owned capacity in entries (zero while shared).
    #[inline(always)]
    pub fn capacity(&self) -> usize {
        if self.is_shared() { 0 } else { self.room() }
    }

    /// The cells of the box that this vector is the last field in front of.
    #[inline(always)]
    fn tail(&self) -> *mut E::Word {
        (self as *const Self as usize + size_of::<Self>()).next_multiple_of(align_of::<E::Word>()) as *mut E::Word
    }

    /// Where the word of entry `index` is, or would be.
    #[inline(always)]
    fn at(&self, index: usize) -> *mut E::Word {
        if self.is_split() && index < self.near_slots() {
            self.tail().wrapping_add(index)
        } else {
            self.ptr.as_ptr().wrapping_add(index)
        }
    }

    /// Where the note of entry `index` is, or would be, in a vector that keeps them.
    #[inline(always)]
    fn note_at(&self, index: usize) -> *mut E::Note {
        self.ptr.as_ptr().wrapping_add(self.cells()).wrapping_sub(index + 1).cast()
    }

    /// The runs the words are in, one after another.
    #[inline]
    fn runs(&self) -> [(*mut E::Word, usize); 2] {
        let len = self.len as usize;
        let near = self.near_slots().min(len);
        [(self.tail(), near), (self.ptr.as_ptr().wrapping_add(near), len - near)]
    }

    /// The heap buffer of a vector that owns one.
    fn buffer(&self) -> Option<(*mut u8, Layout)> {
        if self.cap & (INLINE_FLAG | SHARED_FLAG) != 0 || self.cap == 0 {
            return None;
        }
        let near = self.near_slots();
        Some((self.ptr.as_ptr().wrapping_add(near).cast(), Self::buffer_layout(self.cells() - near)))
    }

    /// Have the entries of a vector that is not shared in a new heap buffer for `cap` of them, with
    /// notes if `noted`.
    #[cold]
    #[inline(never)]
    fn resettle(&mut self, cap: usize, noted: bool) {
        let len = self.len as usize;
        let cells = cap << noted as u32;
        assert!(cap >= len && cells <= CELLS as usize, "entry vector exceeds slot count");
        debug_assert!(!self.is_shared() && noted >= self.is_noted());
        if self.is_inline_storage() {
            self.check_inline_home();
        }
        let p = Self::block(Self::buffer_layout(cells)).cast::<E::Word>();
        let mut at = 0;
        for (run, n) in self.runs() {
            unsafe { std::ptr::copy_nonoverlapping(run, p.add(at), n) };
            at += n;
        }
        if noted {
            for i in 0..len {
                let note = if self.is_noted() { unsafe { self.note_at(i).read() } } else { E::usual() };
                unsafe { p.add(cells - 1 - i).cast::<E::Note>().write(note) };
            }
        }
        if let Some((old, layout)) = self.buffer() {
            unsafe { dealloc(old, layout) };
        }
        self.ptr = unsafe { NonNull::new_unchecked(p) };
        self.cap = cells as u32 | if noted { NOTED_FLAG } else { 0 };
    }

    /// Give the entries of split storage room for `cap` of them: in one buffer if that is too many,
    /// and in the box alone if they all fit.
    #[cold]
    fn resize_split(&mut self, cap: usize) {
        debug_assert!(self.is_split() && self.cells() > self.near_slots());
        if cap > SPLIT_MAX {
            return self.resettle(cap, false);
        }
        let near = self.near_slots();
        let (far, layout) = self.buffer().expect("split storage has one");
        if cap <= near {
            debug_assert!(self.len as usize <= near);
            unsafe { dealloc(far, layout) };
            self.ptr = unsafe { NonNull::new_unchecked(self.tail()) };
            self.cap = near as u32 | INLINE_FLAG;
            return;
        }
        let size = Self::buffer_layout(cap - near);
        let p = unsafe { realloc(far, layout, size.size()) };
        if p.is_null() {
            handle_alloc_error(size);
        }
        self.ptr = unsafe { NonNull::new_unchecked(p.cast::<E::Word>().wrapping_sub(near)) };
        self.cap = SPLIT_FLAG | (near as u32) << NEAR_SHIFT | cap as u32;
    }

    /// Reallocate the owned buffer to exactly `cap` entries (`cap >= len`).
    fn grow_to(&mut self, cap: usize) {
        debug_assert!(!self.is_shared() && cap >= self.len as usize);
        if self.is_split() {
            return self.resize_split(cap);
        }
        let grows = !self.is_noted() && cap != 0 && cap <= CELLS as usize;
        let Some((old, layout)) = self.buffer().filter(|_| grows) else {
            return self.resettle(cap, self.is_noted());
        };
        let _mem = lumen_common::memcat::enter_if_generic(lumen_common::memcat::CategoryTag::PROPS);
        let size = Self::buffer_layout(cap);
        let p = unsafe { realloc(old, layout, size.size()) };
        if p.is_null() {
            handle_alloc_error(size);
        }
        self.ptr = unsafe { NonNull::new_unchecked(p.cast()) };
        self.cap = cap as u32;
    }

    /// [`Self::reserve_exact`], but what is in the cells of a box stays there.
    pub fn reserve_beside(&mut self, additional: usize)
    where
        E::Word: Clone,
        E::Note: Clone,
    {
        let near = self.cells();
        let need = self.len as usize + additional;
        let splits = self.is_inline_storage() && !self.is_noted() && (1..=NEAR_MAX).contains(&near);
        if !splits || need <= near || need > SPLIT_MAX || self.ptr.as_ptr() != self.tail() {
            return self.reserve_exact(additional);
        }
        let p = Self::block(Self::buffer_layout(need - near)).cast::<E::Word>();
        self.ptr = unsafe { NonNull::new_unchecked(p.wrapping_sub(near)) };
        self.cap = SPLIT_FLAG | (near as u32) << NEAR_SHIFT | need as u32;
    }

    /// Guard against the one misuse inline mode cannot survive: this vector having been moved
    /// out of the object whose box holds its storage.
    #[inline(always)]
    fn check_inline_home(&self) {
        let d = (self.ptr.as_ptr() as usize).wrapping_sub(self as *const Self as usize);
        assert!(
            d < INLINE_REACH,
            "inline entry storage moved out of its object"
        );
    }

    /// An inline-mode vector over the `cells` cells at `buf`, in which the words of its first `len`
    /// entries are, and with `noted` their notes from the end on. Built by value for a box under
    /// construction (the fast allocation paths write it straight into the new box, so no home check
    /// runs here).
    ///
    /// # Safety
    /// `buf` must be the inline area of the heap box that will contain the value, valid for `cells`
    /// words for as long as that box's object lives. The value must be written into that box before
    /// anything reads it.
    #[inline(always)]
    pub const unsafe fn inline_raw(buf: *mut E::Word, len: usize, cells: usize, noted: bool) -> Self {
        let () = Self::FITS;
        assert!(cells != 0 && cells <= SPLIT_CELLS as usize && len << noted as u32 <= cells);
        Self {
            ptr: NonNull::new_unchecked(buf),
            len: len as u32,
            cap: cells as u32 | INLINE_FLAG | if noted { NOTED_FLAG } else { 0 },
            of: PhantomData,
        }
    }

    /// Move an owned buffer whose entries fit in `cells` cells (or nothing at all) into `buf`, making
    /// it this vector's inline storage. Other vectors are left alone.
    ///
    /// # Safety
    /// `buf` must be the inline area of the heap box that contains `self`, valid for `cells` words
    /// for as long as that box's object lives.
    pub unsafe fn move_to_inline(&mut self, buf: *mut E::Word, cells: usize) {
        let len = self.len as usize;
        if cells == 0 || self.cap & (SHARED_FLAG | INLINE_FLAG | SPLIT_FLAG) != 0 || len << self.is_noted() as u32 > cells {
            return;
        }
        assert!(cells <= SPLIT_CELLS as usize);
        if let Some((old, layout)) = self.buffer() {
            std::ptr::copy_nonoverlapping(self.ptr.as_ptr(), buf, len);
            if self.is_noted() {
                for i in 0..len {
                    buf.add(cells - 1 - i).cast::<E::Note>().write(self.note_at(i).read());
                }
            }
            dealloc(old, layout);
        }
        self.ptr = NonNull::new_unchecked(buf);
        self.cap = cells as u32 | INLINE_FLAG | self.cap & NOTED_FLAG;
        self.check_inline_home();
    }

    #[inline]
    fn shared_header(&self) -> &SharedHeader {
        debug_assert!(self.is_shared());
        unsafe { &*self.ptr.as_ptr().cast::<u8>().sub(HEADER).cast::<SharedHeader>() }
    }

    /// How many vectors have the block of a shared one.
    pub fn shared_count(&self) -> Option<&Cell<usize>> {
        self.is_shared().then(|| &self.shared_header().strong)
    }

    /// Two vectors sharing the same block.
    pub fn shares_with(&self, other: &Self) -> bool {
        self.is_shared() && other.is_shared() && self.ptr == other.ptr
    }

    /// Move this vector's entries into a shared block, so clones share instead of copying.
    /// No-op when already shared.
    pub fn make_shared(&mut self) {
        if self.is_shared() || self.len == 0 {
            return;
        }
        let (len, noted) = (self.len as usize, self.is_noted());
        let cells = len << noted as u32;
        let block = Self::block(Self::shared_layout(cells));
        unsafe {
            block.cast::<SharedHeader>().write(SharedHeader { strong: Cell::new(1) });
            let words = block.add(HEADER).cast::<E::Word>();
            let mut at = 0;
            for (run, n) in self.runs() {
                std::ptr::copy_nonoverlapping(run, words.add(at), n);
                at += n;
            }
            for i in 0..if noted { len } else { 0 } {
                words.add(cells - 1 - i).cast::<E::Note>().write(self.note_at(i).read());
            }
            if let Some((old, layout)) = self.buffer() {
                dealloc(old, layout);
            }
            self.ptr = NonNull::new_unchecked(words);
        }
        self.cap = cells as u32 | SHARED_FLAG | self.cap & NOTED_FLAG;
    }

    /// Give back the unused tail of an owned heap buffer with room for at least `min_slack` more
    /// entries. Inline, shared and empty vectors are left alone.
    pub fn trim_slack(&mut self, min_slack: usize) {
        let len = self.len as usize;
        if self.buffer().is_some() && len != 0 && self.room() >= len + min_slack {
            self.grow_to(len);
        }
    }

    /// Shrink an owned heap buffer to its length (freeing it when empty). Inline and shared
    /// vectors are left alone. Returns the bytes given back.
    pub fn release_slack(&mut self) -> usize {
        let (len, before) = (self.len as usize, self.cells());
        let Some((old, layout)) = self.buffer().filter(|_| self.room() != len) else {
            return 0;
        };
        if self.is_split() {
            self.resize_split(len);
        } else if len == 0 {
            unsafe { dealloc(old, layout) };
            self.ptr = NonNull::dangling();
            self.cap = 0;
        } else {
            self.grow_to(len);
        }
        (before - self.cells()) * size_of::<E::Word>()
    }

    /// Leave the shared block, which this vector has no more to do with then.
    unsafe fn release_shared(&mut self) {
        let h = self.shared_header();
        let strong = h.strong.get() - 1;
        h.strong.set(strong);
        if strong == 0 {
            let block = (h as *const SharedHeader).cast_mut().cast::<u8>();
            self.drop_entries();
            dealloc(block, Self::shared_layout(self.cells()));
        }
        self.ptr = NonNull::dangling();
        (self.len, self.cap) = (0, 0);
    }

    /// Drop what the cells hold. The vector is empty then.
    #[inline(always)]
    unsafe fn drop_entries(&mut self) {
        self.take_entries(drop);
    }

    #[inline(always)]
    unsafe fn take_entries(&mut self, mut take: impl FnMut(E::Word)) {
        let len = self.len as usize;
        let runs = self.runs();
        self.len = 0;
        for (run, n) in runs {
            for i in 0..n {
                take(std::ptr::read(run.add(i)));
            }
        }
        if self.is_noted() {
            for i in 0..len {
                std::ptr::drop_in_place(self.note_at(i));
            }
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The words that have to be dropped, when that is all there is to do for the vector to go with its box.
    #[inline(always)]
    pub fn held_in_box(&self) -> Option<&[E::Word]> {
        if self.cap & (SPLIT_FLAG | INLINE_FLAG | SHARED_FLAG) != INLINE_FLAG {
            return None;
        }
        // SAFETY: `len` words are there, and a vector with notes has one for each.
        let words = unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len as usize) };
        let done = !self.is_noted() || (0..words.len()).all(|k| !E::holds(unsafe { &*self.note_at(k) }));
        done.then_some(words)
    }

    /// The words of a vector that has all of them in its box, and no notes.
    #[inline(always)]
    pub fn words_in_box(&self) -> Option<&[E::Word]> {
        let kept = self.cap & (SPLIT_FLAG | INLINE_FLAG | NOTED_FLAG | SHARED_FLAG);
        // SAFETY: `len` words are there.
        (kept == INLINE_FLAG).then(|| unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len as usize) })
    }

    /// Take the entries out of a vector that has some in its box, for a dying object's fast teardown: their
    /// words go to `take`. Returns `false`, doing nothing, for owned or shared storage.
    #[inline(always)]
    pub fn take_inline_entries(&mut self, take: impl FnMut(E::Word)) -> bool {
        if self.cap & (INLINE_FLAG | SPLIT_FLAG) == 0 {
            return false;
        }
        unsafe { self.take_entries(take) };
        if self.is_split() {
            self.resize_split(0);
        }
        true
    }

    pub fn clear(&mut self) {
        // SAFETY: the entries are initialized, and gone from the vector afterwards.
        unsafe { if self.is_shared() { self.release_shared() } else { self.drop_entries() } }
    }

    #[inline(always)]
    pub fn word(&self, index: usize) -> Option<&E::Word> {
        (index < self.len as usize).then(|| unsafe { &*self.at(index) })
    }

    /// The note of entry `index`; `None` if that is the usual one and for no entry.
    #[inline(always)]
    pub fn note(&self, index: usize) -> Option<&E::Note> {
        (self.is_noted() && index < self.len as usize).then(|| unsafe { &*self.note_at(index) })
    }

    /// Entry `index` as it lies there, to look at while the vector is borrowed.
    #[inline(always)]
    pub fn peek(&self, index: usize) -> Option<ManuallyDrop<E>> {
        // SAFETY: a bitwise copy that is never dropped.
        let word = unsafe { std::ptr::read(self.word(index)?) };
        let note = self.note(index).map_or_else(E::usual, |n| unsafe { std::ptr::read(n) });
        Some(ManuallyDrop::new(E::of(word, note)))
    }

    #[inline]
    pub fn words(&self) -> Words<'_, E::Word> {
        let [near, rest] = self.word_runs().map(<[E::Word]>::iter);
        Words { near, rest }
    }

    /// The words in order, in the two parts of memory they may be in.
    #[inline(always)]
    pub fn word_runs(&self) -> [&[E::Word]; 2] {
        // SAFETY: that many words are there.
        self.runs().map(|(run, n)| unsafe { std::slice::from_raw_parts(run, n) })
    }

    /// [`Self::peek`] of each entry in order.
    #[inline]
    pub fn entries(&self) -> impl ExactSizeIterator<Item = ManuallyDrop<E>> + '_ {
        (0..self.len()).map(|i| self.peek(i).expect("below the length"))
    }
}

/// The words of an [`EntryVec`] in order.
pub struct Words<'a, W> {
    near: std::slice::Iter<'a, W>,
    rest: std::slice::Iter<'a, W>,
}

impl<'a, W> Iterator for Words<'a, W> {
    type Item = &'a W;
    #[inline]
    fn next(&mut self) -> Option<&'a W> {
        self.near.next().or_else(|| self.rest.next())
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.near.len() + self.rest.len();
        (n, Some(n))
    }
}

impl<W> ExactSizeIterator for Words<'_, W> {}

impl<E: Entry> EntryVec<E>
where
    E::Word: Clone,
    E::Note: Clone,
{
    /// Copy shared entries into an owned buffer with room for `extra` more.
    #[inline(always)]
    fn unshare(&mut self, extra: usize) {
        if self.is_shared() {
            self.unshare_slow(extra);
        }
    }

    #[cold]
    #[inline(never)]
    fn unshare_slow(&mut self, extra: usize) {
        let mut own = self.copy(extra);
        unsafe {
            self.release_shared();
            std::ptr::swap(self, &mut own);
        }
    }

    /// An owned copy with room for `extra` more entries.
    fn copy(&self, extra: usize) -> Self {
        let mut v = Self::new();
        let cap = self.len() + extra;
        if cap != 0 {
            v.resettle(cap, self.is_noted());
        }
        for (i, word) in self.words().enumerate() {
            unsafe {
                v.at(i).write(word.clone());
                if let Some(note) = self.note(i) {
                    v.note_at(i).write(note.clone());
                }
            }
            v.len += 1;
        }
        v
    }

    /// Keep notes from now on, with room for `extra` more entries.
    #[cold]
    #[inline(never)]
    fn take_notes(&mut self, extra: usize) {
        self.unshare(extra);
        if self.is_noted() {
            return self.reserve_exact(extra);
        }
        let len = self.len as usize;
        let need = len + extra;
        if self.is_inline_storage() && self.cells() >= need * 2 {
            self.cap |= NOTED_FLAG;
            for i in 0..len {
                unsafe { self.note_at(i).write(E::usual()) };
            }
            return;
        }
        let cap = if self.buffer().is_some() { self.room().max(need) } else { need };
        self.resettle(cap.max(1), true);
    }

    #[inline]
    pub fn reserve_exact(&mut self, additional: usize) {
        if self.is_shared() {
            return self.unshare(additional);
        }
        let need = self.len as usize + additional;
        if need > self.room() {
            self.grow_to(need);
        }
    }

    /// Room for one more entry.
    #[inline(always)]
    fn make_room(&mut self) {
        if self.is_shared() {
            self.unshare(1);
        } else if self.len as usize == self.room() {
            let cap = self.room();
            self.grow_to(match cap {
                0..2 => cap + 1,
                2..8 => cap * 2,
                _ => cap + cap / 2,
            });
        }
    }

    /// Append the words of an exact-size iterator, with the usual note, after one capacity check.
    #[inline]
    pub fn extend_words(&mut self, words: impl ExactSizeIterator<Item = E::Word>) {
        let n = words.len();
        self.reserve_exact(n);
        for w in words.take(n) {
            self.push_word(w);
        }
    }

    /// Append every entry of an exact-size iterator after one capacity check.
    #[inline]
    pub fn extend_exact(&mut self, entries: impl ExactSizeIterator<Item = E>) {
        let n = entries.len();
        self.reserve_exact(n);
        for e in entries.take(n) {
            self.push(e);
        }
    }

    /// Append `word` with the usual note.
    #[inline]
    pub fn push_word(&mut self, word: E::Word) {
        self.make_room();
        let i = self.len as usize;
        unsafe {
            self.at(i).write(word);
            if self.is_noted() {
                self.note_at(i).write(E::usual());
            }
        }
        self.len += 1;
    }

    #[inline]
    pub fn push(&mut self, entry: E) {
        let (word, note) = entry.parts();
        if E::is_usual(&note) {
            return self.push_word(word);
        }
        if !self.is_noted() {
            self.take_notes(1);
        }
        self.make_room();
        let i = self.len as usize;
        unsafe {
            self.at(i).write(word);
            self.note_at(i).write(note);
        }
        self.len += 1;
    }

    pub fn pop(&mut self) -> Option<E> {
        if self.len == 0 {
            return None;
        }
        self.unshare(0);
        let i = self.len as usize - 1;
        let last = self.peek(i)?;
        self.len = i as u32;
        // SAFETY: the vector has it no more.
        Some(ManuallyDrop::into_inner(last))
    }

    pub fn remove(&mut self, index: usize) -> E {
        self.unshare(0);
        let out = self.peek(index).expect("entry index out of bounds");
        for i in index + 1..self.len as usize {
            unsafe { self.shift(i, i - 1) };
        }
        self.len -= 1;
        ManuallyDrop::into_inner(out)
    }

    /// Have what lies at `from` at `to`, whatever was there.
    unsafe fn shift(&mut self, from: usize, to: usize) {
        std::ptr::copy(self.at(from), self.at(to), 1);
        if self.is_noted() {
            std::ptr::copy(self.note_at(from), self.note_at(to), 1);
        }
    }

    /// Leave the entries at the indices that `keep` is true for.
    pub fn retain(&mut self, mut keep: impl FnMut(usize) -> bool) {
        self.unshare(0);
        let mut out = 0usize;
        for i in 0..self.len as usize {
            if keep(i) {
                if out != i {
                    unsafe { self.shift(i, out) };
                }
                out += 1;
            } else {
                drop(self.peek(i).map(ManuallyDrop::into_inner));
            }
        }
        self.len = out as u32;
    }

    #[inline]
    pub fn word_mut(&mut self, index: usize) -> Option<&mut E::Word> {
        if index >= self.len as usize {
            return None;
        }
        self.unshare(0);
        Some(unsafe { &mut *self.at(index) })
    }

    /// Put `entry` in place of entry `index`, which is given back.
    pub fn replace(&mut self, index: usize, entry: E) -> E {
        // SAFETY: what is lifted is settled right after.
        unsafe {
            let old = self.lift(index).expect("entry index out of bounds");
            self.settle(index, entry);
            old
        }
    }

    /// Take entry `index` out, whose place is not to be looked at until something settles there.
    ///
    /// # Safety
    /// [`Self::settle`] must follow for the same index before any other use of the vector.
    #[inline]
    pub unsafe fn lift(&mut self, index: usize) -> Option<E> {
        if index >= self.len as usize {
            return None;
        }
        self.unshare(0);
        self.peek(index).map(ManuallyDrop::into_inner)
    }

    /// Put `entry` at `index`, whose own was [lifted](Self::lift).
    ///
    /// # Safety
    /// The entry at `index` must have been lifted.
    #[inline]
    pub unsafe fn settle(&mut self, index: usize, entry: E) {
        debug_assert!(index < self.len as usize && !self.is_shared());
        let (word, note) = entry.parts();
        if !self.is_noted() && !E::is_usual(&note) {
            self.take_notes(0);
        }
        self.at(index).write(word);
        if self.is_noted() {
            self.note_at(index).write(note);
        }
    }
}

impl<E: Entry> Clone for EntryVec<E>
where
    E::Word: Clone,
    E::Note: Clone,
{
    fn clone(&self) -> Self {
        if !self.is_shared() {
            return self.copy(0);
        }
        let h = self.shared_header();
        h.strong.set(h.strong.get() + 1);
        Self { ptr: self.ptr, len: self.len, cap: self.cap, of: PhantomData }
    }
}

impl<E: Entry> EntryVec<E> {
    #[inline(never)]
    fn drop_all(&mut self) {
        self.clear();
        if self.is_inline_storage() {
            self.check_inline_home();
        } else if let Some((buffer, layout)) = self.buffer() {
            unsafe { dealloc(buffer, layout) };
        }
    }
}

impl<E: Entry> Drop for EntryVec<E> {
    #[inline]
    fn drop(&mut self) {
        match self.shared_count() {
            Some(count) if count.get() > 1 => count.set(count.get() - 1),
            _ => self.drop_all(),
        }
    }
}

impl<E: Entry> FromIterator<E> for EntryVec<E>
where
    E::Word: Clone,
    E::Note: Clone,
{
    fn from_iter<I: IntoIterator<Item = E>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut v = Self::with_capacity(iter.size_hint().0);
        for e in iter {
            v.push(e);
        }
        v
    }
}

impl<E: Entry> Default for EntryVec<E> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    /// A counted word, and a note that is usually zero.
    struct Item(Rc<usize>, usize);
    impl Entry for Item {
        type Word = Rc<usize>;
        type Note = usize;
        fn usual() -> usize { 0 }
        fn is_usual(note: &usize) -> bool { *note == 0 }
        fn parts(self) -> (Rc<usize>, usize) { (self.0, self.1) }
        fn of(word: Rc<usize>, note: usize) -> Item { Item(word, note) }
    }

    type Vector = EntryVec<Item>;

    fn shown(v: &Vector) -> Vec<(usize, usize)> {
        v.entries().map(|e| (*e.0, e.1)).collect()
    }

    #[test]
    fn notes_come_with_the_first_unusual_one_and_stay_with_their_entries() {
        let word = Rc::new(7);
        let mut v = Vector::new();
        for _ in 0..5 {
            v.push(Item(word.clone(), 0));
        }
        assert!(!v.is_noted());
        v.push(Item(word.clone(), 9));
        v.push_word(word.clone());
        assert!(v.is_noted());
        assert_eq!(shown(&v).iter().map(|e| e.1).collect::<Vec<_>>(), [0, 0, 0, 0, 0, 9, 0]);
        let old = v.replace(1, Item(Rc::new(8), 3));
        assert_eq!((*old.0, old.1), (7, 0));
        drop(old);
        assert_eq!(v.remove(0).1, 0);
        assert_eq!(shown(&v)[..2], [(8, 3), (7, 0)]);
        v.retain(|i| i == 0 || i == 4);
        assert_eq!(shown(&v), [(8, 3), (7, 9)]);
        let copy = v.clone();
        assert_eq!(v.pop().map(|e| e.1), Some(9));
        assert_eq!(shown(&copy), [(8, 3), (7, 9)]);
        drop((v, copy));
        assert_eq!(Rc::strong_count(&word), 1);
    }

    #[test]
    fn a_shared_block_is_copied_on_the_first_change_and_freed_with_its_last_user() {
        for note in [0, 4] {
            let word = Rc::new(1);
            let mut a: Vector = [Item(word.clone(), note), Item(word.clone(), 0)].into_iter().collect();
            a.make_shared();
            let mut b = a.clone();
            assert!(a.shares_with(&b) && b.capacity() == 0 && Rc::strong_count(&word) == 3);
            *b.word_mut(1).unwrap() = Rc::new(2);
            assert!(!b.is_shared());
            assert_eq!((shown(&a), shown(&b)), (vec![(1, note), (1, 0)], vec![(1, note), (2, 0)]));
            drop(a);
            assert_eq!(Rc::strong_count(&word), 2);
            drop(b);
            assert_eq!(Rc::strong_count(&word), 1);
        }
    }

    /// An owner with cells behind its vector, as an object's box has them.
    #[repr(C)]
    struct Boxed<const N: usize> {
        entries: Vector,
        cells: [std::mem::MaybeUninit<u64>; N],
    }

    fn boxed<const N: usize>() -> Box<Boxed<N>> {
        let mut b = Box::new(Boxed { entries: Vector::new(), cells: [std::mem::MaybeUninit::uninit(); N] });
        let at = b.cells.as_mut_ptr().cast();
        unsafe { b.entries.move_to_inline(at, N) };
        b
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn entries_stay_in_the_box_as_long_as_they_can() {
        let word = Rc::new(1);
        let mut b = boxed::<4>();
        for k in 0..4 {
            assert!(b.entries.is_inline_storage());
            b.entries.push(Item(Rc::new(k), 0));
        }
        b.entries.reserve_beside(2);
        assert_eq!(b.entries.near_slots(), 4);
        b.entries.push(Item(word.clone(), 0));
        assert_eq!(shown(&b.entries).iter().map(|e| e.0).collect::<Vec<_>>(), [0, 1, 2, 3, 1]);
        b.entries.push(Item(word.clone(), 5));
        assert!(b.entries.is_noted() && b.entries.near_slots() == 0);
        assert_eq!(shown(&b.entries)[4..], [(1, 0), (1, 5)]);
        drop(b);
        assert_eq!(Rc::strong_count(&word), 1);

        let mut b = boxed::<4>();
        b.entries.push(Item(word.clone(), 0));
        b.entries.push(Item(word.clone(), 6));
        assert!(b.entries.is_inline_storage() && b.entries.is_noted());
        b.entries.push_word(word.clone());
        assert!(!b.entries.is_inline_storage());
        assert_eq!(shown(&b.entries), [(1, 0), (1, 6), (1, 0)]);
        assert!(!b.entries.take_inline_entries(drop));
        drop(b);
        assert_eq!(Rc::strong_count(&word), 1);
    }

    #[test]
    fn slack_is_given_back() {
        let mut v = Vector::with_capacity(10);
        v.push(Item(Rc::new(1), 0));
        assert_eq!(v.release_slack(), 9 * size_of::<Rc<usize>>());
        v.push(Item(Rc::new(2), 1));
        v.reserve_exact(6);
        assert_eq!(v.release_slack(), 12 * size_of::<Rc<usize>>());
        assert_eq!(shown(&v), [(1, 0), (2, 1)]);
        v.clear();
        v.release_slack();
        assert_eq!((v.capacity(), v.len()), (0, 0));
    }
}
