//! [`StrCore`]: the refcounted byte buffer every language string is built on.
//!
//! An immutable, exactly sized `Rc<str>` makes an append loop (`s += x`) O(n²): every step
//! materializes a fresh allocation of the whole accumulated string. `StrCore` is the classic
//! engine fix (QuickJS's JSString): `{strong, len, cap}` header + bytes, one thin pointer. When a
//! string is *uniquely referenced* an append writes in place (amortized by capacity doubling);
//! shared strings copy first, exactly like `Rc::make_mut`.
//!
//! The bytes are arbitrary: the encoding layers ([`super::Utf8Str`], [`super::ByteStr`]) decide
//! what they mean. Capacity beyond `len` is invisible to every reader.
//!
//! Like `Rc`, `StrCore` is neither `Send` nor `Sync` (non-atomic count; one thread per heap).
//!
//! ## Concatenations
//!
//! A long `a + b` is a *cons* node ([`ConsHdr`]) holding both operands until something reads the
//! bytes, then the one flat buffer. Chains are flattened and dropped iteratively. Two bits of the
//! node's `spare` word ([`CONS_LAYER_BITS`]) belong to the encoding layer (UTF-8 records whether
//! the first / last character is half of a smuggled surrogate pair).
//!
//! ## Views
//!
//! A piece of a long string ([`StrCore::sub`]) is a *view*: a [`ViewHdr`] (the same header, then
//! the offset of its bytes in the string that owns them, the *root*, and a counted reference to
//! it) instead of a copy. A view of a view points at the root directly, so there are never chains.
//! Views never own spare capacity (so they are never appended to in place) and are at least
//! [`VIEW_MIN`] bytes long.
//!
//! A root whose only references are its views, and whose views cover little of it, is
//! *compacted* ([`compact_views`]): the bytes the views use are copied into one tight buffer,
//! the views are repointed at it, and the root is freed. Roots with compactable views are in a
//! driver-owned registry with the list of its views for this (coroutine threads use their
//! driver's registry under the exclusive handoff). Compaction moves view bytes, so it
//! runs only where nothing can hold a slice borrowed from one: between host tasks. Compiled
//! programs instead bound the root size per view. Their counted references pin the root.
//!
//! ## Hash
//!
//! [`StrCore::cached_hash`] is a seeded 32-bit hash of the bytes, computed on first use and
//! cached in the header's fourth word (`spare`), unused by flat strings and views otherwise, so the
//! header stays 16 bytes and every JIT offset is unchanged. 0 means "not computed". An append in
//! place clears it; a concatenation node flattens and caches the hash in its flat buffer (the
//! node's own `spare` holds its layer bits). Python dict keys use it; JS
//! keeps hashing through `std::hash::Hash` and never fills the cache, so JS code that writes
//! string bytes directly (the optimizing tier only reads them) needs no invalidation.
//!
//! A language whose tables are laid out by a hash of its own keeps that one there instead
//! ([`StrCore::own_hash`], as Luau does), with [`OWN_HASH`] set. The word holds whichever of the two
//! was asked for last, and only two of the same kind are compared.

use alloc::alloc::{alloc, dealloc, Layout};
#[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
use alloc::vec::Vec;
use core::cell::Cell;
use core::ptr::NonNull;
use lumen_common::short_bytes::{copy_and_is_ascii, Room};
use lumen_common::work;

#[cfg(feature = "hosted")]
mod held;
#[cfg(feature = "hosted")]
pub use held::strings_held;

#[repr(C, align(8))]
pub(super) struct Header {
    /// Saturates at `u32::MAX` (then the string is immortal); see [`STRONG_STICKY`].
    strong: Cell<u32>,
    len: Cell<u32>,
    cap: Cell<u32>,
    /// Flat strings and views: the cached hash, 0 when not computed (see
    /// [`StrCore::cached_hash`]).
    /// Concatenation nodes: [`CONS_LAYER_BITS`].
    spare: Cell<u32>,
    // `cap` bytes follow.
}

/// See the module docs. One pointer.
#[repr(transparent)]
pub struct StrCore {
    p: NonNull<Header>,
}

const HDR: usize = core::mem::size_of::<Header>();
/// Offsets of the header's `u32` byte length and `u32` capacity (with [`ASCII_HINT`]), for a
/// JIT's inline length.
pub const LEN_OFFSET: usize = core::mem::offset_of!(Header, len);
pub const CAP_OFFSET: usize = core::mem::offset_of!(Header, cap);
/// Offset of the header's strong count (a JIT's inline retain / release).
pub const STRONG_OFFSET: usize = core::mem::offset_of!(Header, strong);
/// A strong count at this value never changes again: a string with 2^32 references leaks
/// rather than wrapping into a premature free.
pub const STRONG_STICKY: u32 = u32::MAX;
/// Offset of the content bytes from the header (a JIT's inline byte read).
pub const DATA_OFFSET: usize = HDR;

/// Top bit of `cap`: the content is KNOWN all-ASCII. Purely a hint — never set for non-ASCII
/// content, may be clear for ASCII content. Maintained by every constructor/mutator; capacity
/// readers mask it off.
pub const ASCII_HINT: u32 = 1 << 31;
/// Bit 30 of `cap`: the header is a [`ViewHdr`] (its bytes are elsewhere; capacity 0).
pub const VIEW: u32 = 1 << 30;
/// Bit 29 of `cap`: the string has been the root of views (it may be in the registry).
pub const ROOT: u32 = 1 << 29;
/// Bit 28 of `cap`: the header is a [`ConsHdr`], a lazy concatenation (capacity 0). As with a
/// [`VIEW`], [`ASCII_HINT`] tells of its content, whose bytes are elsewhere.
pub const CONS: u32 = 1 << 28;
/// The capacity bits of `cap`.
pub const CAP_MASK: u32 = CONS - 1;
/// The most bytes a string can have.
pub const MAX_LEN: usize = CAP_MASK as usize;
/// The shortest result `a + b` is left as a lazy concatenation (a [`ConsHdr`]) instead of being
/// copied. JS's inline one-byte compare relies on this exceeding one byte.
pub const CONS_MIN: usize = 256;
/// The bits of a concatenation node's `spare` word the encoding layer owns.
pub const CONS_LAYER_BITS: u32 = 3;
/// Offset of the word with a flat string's or a view's hash ([`StrCore::cached_hash`]), and the
/// least a hash is: a smaller value there is none.
pub const HASH_OFFSET: usize = core::mem::offset_of!(Header, spare);
pub const HASH_MIN: u32 = CONS_LAYER_BITS + 1;
/// The bit that tells a hash of the language's own from the seeded one.
pub(super) const OWN_HASH: u32 = 1 << 31;
/// Offsets of a view's root pointer and byte offset (a JIT's inline byte read of a view).
pub const VIEW_ROOT_OFFSET: usize = core::mem::offset_of!(ViewHdr, root);
pub const VIEW_OFF_OFFSET: usize = core::mem::offset_of!(ViewHdr, off);
/// Offset of a concatenation's flat buffer, null until something read its bytes.
#[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
pub const CONS_FLAT_OFFSET: usize = core::mem::offset_of!(ConsHdr, flat);
/// The shortest piece made a view: below it a copy (16-byte header + the bytes) is no bigger
/// than a view (32-byte header + its registry entry). JS's inline one-byte string compare
/// relies on views never being that short.
pub const VIEW_MIN: usize = 32;
#[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
/// The shortest root views are taken of (pieces of short strings are copied).
const VIEW_ROOT_MIN: usize = 256;

/// The header of a view (see the module docs).
#[repr(C)]
struct ViewHdr {
    h: Header,
    /// The root, one counted reference.
    root: NonNull<Header>,
    /// Where the bytes start in the root's.
    off: u32,
    /// Index in the root's registry entry, or u32::MAX for a bounded view.
    slot: u32,
}

#[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
impl ViewHdr {
    #[inline]
    unsafe fn data(&self) -> *const u8 {
        (self.root.as_ptr() as *const u8).add(HDR + self.off as usize)
    }
}

#[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
/// A lazy concatenation: `left + right` until something reads the bytes, then a counted
/// reference to the one flat buffer holding them (`left`/`right` released). `h.len` is the
/// total byte length from the start. Chains are flattened and dropped iteratively, so a
/// million-deep `s = s + x` history costs no stack.
#[repr(C)]
struct ConsHdr {
    h: Header,
    left: Cell<Option<NonNull<Header>>>,
    right: Cell<Option<NonNull<Header>>>,
    flat: Cell<Option<NonNull<Header>>>,
}

#[cfg(feature = "hosted")]
/// The registry entry of a root with views.
struct Root {
    views: Vec<NonNull<ViewHdr>>,
    /// Sum of the views' lengths (overlaps counted twice). `u64`: many views of one large root
    /// sum past `usize::MAX` on 32-bit targets.
    bytes: u64,
}

#[cfg(feature = "hosted")]
/// Views are on unless `LUMEN_NO_STR_VIEWS` is set (A/B measurement).
fn views_on() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        0 => {
            let on = std::env::var_os("LUMEN_NO_STR_VIEWS").is_none();
            ON.store(if on { 1 } else { 2 }, Relaxed);
            on
        }
        v => v == 1,
    }
}

#[cfg(feature = "hosted")]
/// Driver-owned view registry shared only under a coroutine's exclusive ping-pong handoff.
/// Views can be created on a pooled coroutine thread and dropped/compacted by its driver.
#[derive(Default)]
pub struct ViewRegistry {
    roots: core::cell::RefCell<lumen_common::fasthash::FastMap<usize, Root>>,
    native_stacks: Cell<usize>,
    generation: Cell<u32>,
    scanned: Cell<u32>,
    skipped: Cell<u32>,
}
#[cfg(feature = "hosted")]
impl ViewRegistry {
    /// A native stack that may borrow view bytes is parked (compaction must wait).
    pub fn start_native_stack(&self) {
        self.native_stacks.set(self.native_stacks.get() + 1);
    }
    pub fn finish_native_stack(&self) {
        self.native_stacks.set(self.native_stacks.get() - 1);
    }
}
#[cfg(feature = "hosted")]
/// Whether no parked native stack can hold borrowed view bytes (see
/// [`ViewRegistry::start_native_stack`]).
pub fn views_can_compact() -> bool {
    ROOTS.with(|state| state.borrow().native_stacks.get() == 0)
}
// Like the heap state, access is exclusive because the driver parks while a coroutine runs.
#[cfg(feature = "hosted")]
unsafe impl Send for ViewRegistry {}
#[cfg(feature = "hosted")]
unsafe impl Sync for ViewRegistry {}
#[cfg(feature = "hosted")]
thread_local! {
    static ROOTS: core::cell::RefCell<std::sync::Arc<ViewRegistry>> =
        core::cell::RefCell::new(std::sync::Arc::new(ViewRegistry::default()));
}
/// This thread's current registry.
#[cfg(feature = "hosted")]
pub fn view_registry_handle() -> std::sync::Arc<ViewRegistry> {
    ROOTS.with(|state| state.borrow().clone())
}
/// Make `state` this thread's registry; returns the previous one.
#[cfg(feature = "hosted")]
pub fn enter_view_registry(state: std::sync::Arc<ViewRegistry>) -> std::sync::Arc<ViewRegistry> {
    ROOTS.with(|current| core::mem::replace(&mut *current.borrow_mut(), state))
}
#[cfg(feature = "hosted")]
fn with_roots<R>(
    f: impl FnOnce(&core::cell::RefCell<lumen_common::fasthash::FastMap<usize, Root>>) -> R,
) -> R {
    ROOTS.with(|state| f(&state.borrow().roots))
}

#[cfg(feature = "hosted")]
fn bump_generation() {
    ROOTS.with(|state| {
        let s = state.borrow();
        s.generation.set(s.generation.get().wrapping_add(1));
    });
}

#[cfg(feature = "hosted")]
const RESCAN_EVERY: u32 = 32;

#[cfg(feature = "hosted")]
/// Whether a compaction scan is worth its cost: the registry changed since the last one, or
/// enough calls passed that a root may have become eligible through plain string drops.
pub fn scan_due() -> bool {
    ROOTS.with(|state| {
        let s = state.borrow();
        if s.roots.borrow().is_empty() {
            return false;
        }
        let skipped = s.skipped.get();
        if s.generation.get() == s.scanned.get() && skipped < RESCAN_EVERY {
            s.skipped.set(skipped + 1);
            return false;
        }
        s.scanned.set(s.generation.get());
        s.skipped.set(0);
        true
    })
}

fn layout(cap: u32) -> Layout {
    Layout::from_size_align(HDR + cap as usize, core::mem::align_of::<Header>())
        .expect("string too large")
}

#[cfg(feature = "hosted")]
#[inline(always)]
fn mem_category() -> lumen_common::memcat::Guard {
    lumen_common::memcat::enter_if_generic(lumen_common::memcat::CategoryTag::STRINGS)
}

impl StrCore {
    /// Allocate with `cap` bytes of capacity, seeding `content` (must fit).
    #[cfg(feature = "hosted")]
    fn alloc(content: &[u8], cap: u32) -> StrCore {
        Self::try_alloc(content, cap).expect("string too large or allocation failed")
    }

    /// Copy bytes without panicking on exhausted memory or a reserved capacity bit.
    pub fn try_from_bytes(bytes: &[u8]) -> Option<StrCore> {
        Self::try_alloc(bytes, u32::try_from(bytes.len()).ok()?)
    }

    fn try_alloc(content: &[u8], cap: u32) -> Option<StrCore> {
        if content.len() > cap as usize || cap > CAP_MASK {
            return None;
        }
        unsafe {
            #[cfg(feature = "hosted")]
            let _mem = mem_category();
            #[cfg(feature = "hosted")]
            crate::footprint::count(HDR + cap as usize);
            let p = NonNull::new(alloc(layout(cap)) as *mut Header)?;
            // The hint holds for `content`; constructors that append more bytes afterwards
            // re-AND it with the extra bytes' ASCII-ness (see concat2/concat_grown).
            let data = (p.as_ptr() as *mut u8).add(HDR);
            let hint = if copy_and_is_ascii(content, data) { ASCII_HINT } else { 0 };
            p.as_ptr().write(Header {
                strong: Cell::new(1),
                len: Cell::new(content.len() as u32),
                cap: Cell::new(cap | hint),
                spare: Cell::new(0),
            });
            Some(StrCore { p })
        }
    }

    /// An empty string with room for `bytes` bytes (see [`StrCore::append_in_place`]).
    #[cfg(feature = "hosted")]
    pub fn with_room(bytes: usize) -> StrCore {
        StrCore::alloc(b"", u32::try_from(bytes).expect("string too large"))
    }

    /// Itself, or a copy of its content if it has room for far more than that.
    #[cfg(feature = "hosted")]
    pub fn fitted(self) -> StrCore {
        let (len, cap) = (self.hdr().len.get(), self.hdr().cap.get() & CAP_MASK);
        if cap.saturating_sub(len) <= len / 4 + 16 {
            return self;
        }
        StrCore::from_bytes(self.as_bytes())
    }

    /// An exactly sized copy of `bytes`.
    #[inline]
    #[cfg(feature = "hosted")]
    pub fn from_bytes(bytes: &[u8]) -> StrCore {
        StrCore::alloc(bytes, u32::try_from(bytes.len()).expect("string too large"))
    }

    /// A string filled straight from `read` (the `read(2)` shape: bytes written, 0 at the end),
    /// so the bytes exist once, in the string. `size_hint` is the expected length; a source that
    /// turns out longer grows the buffer. The ASCII hint is left clear.
    #[cfg(feature = "hosted")]
    pub fn from_reader<E>(
        size_hint: usize,
        mut read: impl FnMut(&mut [u8]) -> Result<usize, E>,
    ) -> Result<StrCore, E> {
        let cap = size_hint.saturating_add(1);
        assert!(cap <= CAP_MASK as usize, "string too large");
        let mut s = unsafe {
            let _mem = mem_category();
            crate::footprint::count(HDR + cap);
            let p = std::alloc::alloc_zeroed(layout(cap as u32)) as *mut Header;
            let p = NonNull::new(p).expect("allocation failed");
            p.as_ptr().write(Header {
                strong: Cell::new(1),
                len: Cell::new(0),
                cap: Cell::new(cap as u32),
                spare: Cell::new(0),
            });
            StrCore { p }
        };
        let mut len = 0usize;
        loop {
            let cap = (s.hdr().cap.get() & CAP_MASK) as usize;
            if len == cap {
                s.grow_zeroed(cap);
            }
            let cap = (s.hdr().cap.get() & CAP_MASK) as usize;
            let buf = unsafe { core::slice::from_raw_parts_mut(s.data_mut().add(len), cap - len) };
            let n = read(buf)?;
            if n == 0 {
                break;
            }
            len += n;
        }
        s.hdr().len.set(len as u32);
        Ok(s)
    }

    /// Double the capacity of a flag-free, uniquely owned string; the new bytes are zero.
    #[cfg(feature = "hosted")]
    fn grow_zeroed(&mut self, cap: usize) {
        let grown = (cap * 2).min(CAP_MASK as usize);
        assert!(grown > cap, "string too large");
        crate::footprint::count(HDR + grown);
        unsafe {
            let p = std::alloc::realloc(self.p.as_ptr() as *mut u8, layout(cap as u32), HDR + grown);
            self.p = NonNull::new(p as *mut Header).expect("allocation failed");
            self.hdr().cap.set(grown as u32);
            core::ptr::write_bytes(self.data_mut().add(cap), 0, grown - cap);
        }
    }

    #[inline]
    #[cfg(feature = "hosted")]
    fn data_mut(&mut self) -> *mut u8 {
        unsafe { (self.p.as_ptr() as *mut u8).add(HDR) }
    }

    /// Whether the content is KNOWN all-ASCII (see [`ASCII_HINT`]).
    #[inline]
    pub fn ascii_hint(&self) -> bool {
        self.hdr().cap.get() & ASCII_HINT != 0
    }

    /// Record content found to be all-ASCII (mutators clear the hint again as needed).
    #[inline]
    pub fn mark_ascii(&self) {
        let h = self.hdr();
        h.cap.set(h.cap.get() | ASCII_HINT);
    }

    #[inline]
    fn and_ascii(&self, extra_is_ascii: bool) {
        if !extra_is_ascii {
            let h = self.hdr();
            h.cap.set(h.cap.get() & !ASCII_HINT);
        }
    }

    /// The two halves concatenated (a single copy of each into the result).
    #[cfg(feature = "hosted")]
    pub fn concat2(a: &[u8], b: &[u8]) -> StrCore {
        Self::try_concat(a, b).expect("string too large or allocation failed")
    }

    /// A single flat buffer, with no intermediate or deferred allocation.
    pub fn try_concat(a: &[u8], b: &[u8]) -> Option<StrCore> {
        Self::try_concat_n(&[a, b])
    }

    /// The parts concatenated in one allocation. None when it is too large or memory ran out.
    pub fn try_concat_n(parts: &[&[u8]]) -> Option<StrCore> {
        let total = Self::joined_len(0, parts)?;
        let mut s = StrCore::try_alloc(b"", total)?;
        // SAFETY: this new flat buffer is exactly large enough for the parts.
        unsafe { s.write_tail(parts, total) };
        Some(s)
    }

    #[inline]
    fn joined_len(start: usize, parts: &[&[u8]]) -> Option<u32> {
        let len = parts.iter().try_fold(start, |sum, p| sum.checked_add(p.len()))?;
        (len <= CAP_MASK as usize).then_some(len as u32)
    }

    /// # Safety
    /// This is a unique flat buffer with room for `total`, its length plus all the parts.
    #[inline]
    unsafe fn write_tail(&mut self, parts: &[&[u8]], total: u32) {
        let mut at = (self.p.as_ptr() as *mut u8).wrapping_add(HDR + self.len());
        let mut ascii = true;
        for p in parts {
            // SAFETY: these destinations are all in the unoccupied tail.
            ascii &= unsafe { copy_and_is_ascii(p, at) };
            at = at.wrapping_add(p.len());
        }
        self.hdr().len.set(total);
        self.hdr().spare.set(0);
        self.and_ascii(ascii);
    }

    /// A string of `len` bytes that `fill` writes, in one allocation. None when it is too large
    /// or memory ran out.
    pub fn try_filled(len: usize, fill: impl FnOnce(&mut [u8])) -> Option<StrCore> {
        let s = StrCore::try_alloc(b"", u32::try_from(len).ok()?)?;
        // SAFETY: the buffer has room for `len` bytes and nothing else refers to it yet.
        let out = unsafe { core::slice::from_raw_parts_mut((s.p.as_ptr() as *mut u8).add(HDR), len) };
        out.fill(0);
        fill(out);
        s.hdr().len.set(len as u32);
        s.and_ascii(out.is_ascii());
        Some(s)
    }

    /// The parts concatenated in one allocation.
    #[cfg(feature = "hosted")]
    pub fn concat_n(parts: &[&[u8]]) -> StrCore {
        Self::try_concat_n(parts).expect("string too large or allocation failed")
    }

    #[inline]
    fn hdr(&self) -> &Header {
        unsafe { self.p.as_ref() }
    }

    #[inline]
    fn data(&self) -> *const u8 {
        #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
        {
            let cap = self.hdr().cap.get();
            if cap & (VIEW | CONS) != 0 {
                return self.data_indirect(cap);
            }
        }
        unsafe { (self.p.as_ptr() as *const u8).add(HDR) }
    }

    #[inline(never)]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    fn data_indirect(&self, cap: u32) -> *const u8 {
        unsafe {
            if cap & VIEW != 0 {
                return (*(self.p.as_ptr() as *const ViewHdr)).data();
            }
            (self.flat_buffer().as_ptr() as *const u8).add(HDR)
        }
    }

    /// Whether this string is a lazy concatenation not flattened yet or already flattened
    /// (see the module docs).
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn is_cons(&self) -> bool {
        self.hdr().cap.get() & CONS != 0
    }

    /// The encoding layer's bits of a concatenation node ([`CONS_LAYER_BITS`]); 0 otherwise.
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn cons_layer_bits(&self) -> u32 {
        if !self.is_cons() {
            return 0;
        }
        self.hdr().spare.get() & CONS_LAYER_BITS
    }

    /// The flat buffer of a concatenation node, building it on the first read.
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    fn flat_buffer(&self) -> NonNull<Header> {
        match self.try_flat_buffer() {
            Some(f) => f,
            None => alloc::alloc::handle_alloc_error(layout(self.hdr().len.get())),
        }
    }

    /// Build the flat buffer of a concatenation node now; false when memory is exhausted (the
    /// node is left as it was). Every read of the bytes that follows a success is infallible.
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn try_flatten(&self) -> bool {
        !self.is_cons() || self.try_flat_buffer().is_some()
    }

    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    fn try_flat_buffer(&self) -> Option<NonNull<Header>> {
        debug_assert!(self.is_cons());
        let c = unsafe { &*(self.p.as_ptr() as *const ConsHdr) };
        if let Some(f) = c.flat.get() {
            return Some(f);
        }
        let total = self.hdr().len.get() as usize;
        let out = StrCore::try_alloc(b"", total as u32)?;
        let mut stack: Vec<NonNull<Header>> = Vec::new();
        stack.try_reserve(8).ok()?;
        stack.push(self.p);
        unsafe {
            let dst = (out.p.as_ptr() as *mut u8).add(HDR);
            let mut at = 0;
            while let Some(n) = stack.pop() {
                let nh = n.as_ref();
                let leaf = if nh.cap.get() & CONS != 0 {
                    let nc = &*(n.as_ptr() as *const ConsHdr);
                    match nc.flat.get() {
                        Some(f) => f,
                        None => {
                            stack.try_reserve(2).ok()?;
                            stack.push(nc.right.get()?);
                            stack.push(nc.left.get()?);
                            continue;
                        }
                    }
                } else {
                    n
                };
                let piece = core::mem::ManuallyDrop::new(StrCore { p: leaf });
                let bytes = piece.as_bytes();
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(at), bytes.len());
                at += bytes.len();
            }
            debug_assert_eq!(at, total);
            out.hdr().len.set(total as u32);
            out.and_ascii(self.ascii_hint());
            let (l, r) = (c.left.take(), c.right.take());
            let flat = out.p;
            core::mem::forget(out);
            c.flat.set(Some(flat));
            release_all([l, r]);
            Some(flat)
        }
    }

    /// `a + b` without copying when the result is long: a lazy concatenation, flattened on
    /// first read. `None` when the result is short or one side is empty. `layer` runs only when
    /// a node would be made: `None` refuses it (the encoding cannot join these bytes as they
    /// are), `Some(bits)` gives the node's [`CONS_LAYER_BITS`].
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn cons_with(
        a: &StrCore,
        b: &StrCore,
        layer: impl FnOnce() -> Option<u32>,
    ) -> Option<StrCore> {
        let total = a.len().checked_add(b.len())?;
        if total < CONS_MIN || a.is_empty() || b.is_empty() {
            return None;
        }
        let bits = layer()?;
        debug_assert!(bits & !CONS_LAYER_BITS == 0);
        let total = u32::try_from(total).ok().filter(|&t| t <= CAP_MASK)?;
        StrCore::cons_node(a, b, total, bits)
    }

    /// [`StrCore::cons_with`] for an encoding without layer bits.
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn cons(a: &StrCore, b: &StrCore) -> Option<StrCore> {
        StrCore::cons_with(a, b, || Some(0))
    }

    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    fn cons_node(a: &StrCore, b: &StrCore, total: u32, spare: u32) -> Option<StrCore> {
        let ascii = if a.ascii_hint() && b.ascii_hint() { ASCII_HINT } else { 0 };
        unsafe {
            #[cfg(feature = "hosted")]
            let _mem = mem_category();
            #[cfg(feature = "hosted")]
            crate::footprint::count(size_of::<ConsHdr>());
            let p = NonNull::new(alloc(Layout::new::<ConsHdr>()) as *mut ConsHdr)?;
            bump(&a.hdr().strong);
            bump(&b.hdr().strong);
            p.as_ptr().write(ConsHdr {
                h: Header {
                    strong: Cell::new(1),
                    len: Cell::new(total),
                    cap: Cell::new(CONS | ascii),
                    spare: Cell::new(spare),
                },
                left: Cell::new(Some(a.p)),
                right: Cell::new(Some(b.p)),
                flat: Cell::new(None),
            });
            Some(StrCore { p: p.cast() })
        }
    }

    /// The byte length (no flattening).
    #[inline]
    pub fn len(&self) -> usize {
        self.hdr().len.get() as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All of `parts` concatenated. A long part at either end (a growing accumulator in `s = s + a + b`
    /// or `s = a + b + s`) stays a lazy concatenation (`cons`, the layer's) with the rest;
    /// everything else is one allocation.
    #[cfg(feature = "hosted")]
    pub fn concat_all_with(
        parts: &[&StrCore],
        cons: impl Fn(&StrCore, &StrCore) -> Option<StrCore>,
    ) -> StrCore {
        let one = |parts: &[&StrCore]| match parts {
            [one] => (*one).clone(),
            _ => StrCore::concat_cores(parts),
        };
        let joined = match parts {
            [first, rest @ ..] if first.len() >= CONS_MIN => match one(rest) {
                rest if rest.is_empty() => Some((*first).clone()),
                rest => cons(first, &rest),
            },
            [rest @ .., last] if last.len() >= CONS_MIN => match one(rest) {
                rest if rest.is_empty() => Some((*last).clone()),
                rest => cons(&rest, last),
            },
            _ => None,
        };
        joined.unwrap_or_else(|| StrCore::concat_cores(parts))
    }

    /// The parts' bytes concatenated in one allocation.
    #[cfg(feature = "hosted")]
    pub fn concat_cores(parts: &[&StrCore]) -> StrCore {
        let total: usize = parts.iter().map(|p| p.len()).sum();
        let s = StrCore::alloc(b"", u32::try_from(total).expect("string too large"));
        let mut at = 0;
        unsafe {
            let data = (s.p.as_ptr() as *mut u8).add(HDR);
            for p in parts {
                let p = p.as_bytes();
                core::ptr::copy_nonoverlapping(p.as_ptr(), data.add(at), p.len());
                at += p.len();
            }
            s.hdr().len.set(total as u32);
        }
        s.and_ascii(parts.iter().all(|p| p.ascii_hint() || p.as_bytes().is_ascii()));
        s
    }

    /// `piece` (a subslice of `self`) as a string: a view of `self`'s root when it is long
    /// enough to be worth one (see the module docs), else a copy (or `self` for all of it).
    #[cfg(feature = "hosted")]
    pub fn sub(&self, piece: &[u8]) -> StrCore {
        self.try_sub(piece, true).expect("string too large or allocation failed")
    }

    /// A piece of an already flattened string without a host registry. Count the
    /// original allocation, even for a view of a view or a buffer with spare room.
    #[cfg(feature = "aot-dynamic-base")]
    pub(crate) fn try_piece(&self, piece: &[u8]) -> Option<StrCore> {
        self.try_sub(piece, false)
    }

    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    fn try_sub(&self, piece: &[u8], compact: bool) -> Option<StrCore> {
        if piece.len() < VIEW_MIN && self.len() >= VIEW_MIN {
            return Self::try_from_bytes(piece);
        }
        if !self.try_flatten() { return None; }
        let whole = self.as_bytes();
        let at = (piece.as_ptr() as usize).wrapping_sub(whole.as_ptr() as usize);
        if at == 0 && piece.len() == whole.len() { return Some(self.clone()); }
        if piece.len() < VIEW_MIN { return Self::try_from_bytes(piece); }
        #[cfg(feature = "hosted")]
        if compact && !views_on() { return Self::try_from_bytes(piece); }
        if at > whole.len() || piece.len() > whole.len() - at {
            debug_assert!(false, "StrCore::sub of a foreign slice");
            return Self::try_from_bytes(piece);
        }
        // SAFETY: a view owns a reference directly to its flat root.
        let root = if self.is_view() {
            unsafe { (*(self.p.as_ptr() as *const ViewHdr)).root }
        } else if self.is_cons() {
            self.flat_buffer()
        } else {
            self.p
        };
        let rh = unsafe { root.as_ref() };
        if (rh.len.get() as usize) < VIEW_ROOT_MIN
            || !compact && (rh.cap.get() & CAP_MASK) as usize > piece.len().saturating_mul(4)
        {
            return Self::try_from_bytes(piece);
        }
        let ascii = self.ascii_hint() || compact && piece.is_ascii();
        // SAFETY: the checked subslice stays inside this flat allocation. Publish
        // one initialized view holding one reference only after allocation succeeds.
        unsafe {
            #[cfg(feature = "hosted")]
            let _mem = mem_category();
            #[cfg(feature = "hosted")]
            crate::footprint::count(size_of::<ViewHdr>());
            let v = alloc(Layout::new::<ViewHdr>()) as *mut ViewHdr;
            let v = NonNull::new(v)?;
            bump(&rh.strong);
            rh.cap.set(rh.cap.get() | ROOT);
            let slot = u32::MAX;
            #[cfg(feature = "hosted")]
            let slot = if compact { with_roots(|r| {
                bump_generation();
                let mut r = r.borrow_mut();
                let e = r.entry(root.as_ptr() as usize).or_insert_with(|| Root {
                    views: Vec::new(),
                    bytes: 0,
                });
                e.views.push(v);
                e.bytes += piece.len() as u64;
                (e.views.len() - 1) as u32
            }) } else { slot };
            v.as_ptr().write(ViewHdr {
                h: Header {
                    strong: Cell::new(1),
                    len: Cell::new(piece.len() as u32),
                    cap: Cell::new(VIEW | if ascii { ASCII_HINT } else { 0 }),
                    spare: Cell::new(0),
                },
                root,
                off: (piece.as_ptr() as usize - (root.as_ptr() as usize + HDR)) as u32,
                slot,
            });
            Some(StrCore { p: v.cast() })
        }
    }

    /// Whether this string is a view (see the module docs).
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn is_view(&self) -> bool {
        self.hdr().cap.get() & VIEW != 0
    }

    /// `prefix + self` as a view of `self`'s root, when `self` is a view whose root holds
    /// exactly `prefix` right before it. Lets a chain of prefixed strings ("bound bound … f")
    /// share one buffer instead of copying the whole string per link.
    #[cfg(feature = "hosted")]
    pub fn view_extend_front(&self, prefix: &[u8]) -> Option<StrCore> {
        if !self.is_view() {
            return None;
        }
        let (root, off) = unsafe {
            let v = &*(self.p.as_ptr() as *const ViewHdr);
            (
                core::mem::ManuallyDrop::new(StrCore { p: v.root }),
                v.off as usize,
            )
        };
        let start = off.checked_sub(prefix.len())?;
        let whole = root.as_bytes();
        if whole.get(start..off)? != prefix {
            return None;
        }
        let piece = whole.get(start..off + self.len())?;
        Some(root.sub(piece))
    }

    #[cold]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    unsafe fn drop_indirect(&mut self, cap: u32) {
        if cap & VIEW != 0 {
            self.drop_view();
            return;
        }
        release_all([Some(self.p)]);
    }

    /// Free a view whose last reference is going: unregister it and release its root.
    #[cold]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    unsafe fn drop_view(&mut self) {
        let v = self.p.as_ptr() as *mut ViewHdr;
        #[cfg(feature = "hosted")]
        if (*v).slot != u32::MAX { Self::unregister_view(v); }
        let root = (*v).root;
        dealloc(v as *mut u8, Layout::new::<ViewHdr>());
        drop(StrCore { p: root });
    }

    #[cfg(feature = "hosted")]
    unsafe fn unregister_view(v: *mut ViewHdr) {
        let (root, slot, len) = ((*v).root, (*v).slot as usize, (*v).h.len.get() as usize);
        // A string can go after the registry of its thread when that ends.
        let _ = ROOTS.try_with(|state| {
            let state = state.borrow();
            state.generation.set(state.generation.get().wrapping_add(1));
            let mut r = state.roots.borrow_mut();
            let key = root.as_ptr() as usize;
            if let Some(e) = r.get_mut(&key) {
                e.views.swap_remove(slot);
                if let Some(moved) = e.views.get(slot) {
                    (*moved.as_ptr()).slot = slot as u32;
                }
                e.bytes = e.bytes.saturating_sub(len as u64);
                if e.views.is_empty() {
                    r.remove(&key);
                } else if e.views.capacity() > 64 && e.views.len() < e.views.capacity() / 4 {
                    // A split's list of 100k views must not stay that big when 1% survive.
                    e.views.shrink_to(e.views.len() * 2);
                }
            }
        });
    }

    /// The content (flattens a concatenation).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.data(), self.hdr().len.get() as usize) }
    }

    /// Pointer identity (cache keys — same contract as `Rc::as_ptr`).
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.p.as_ptr() as *const u8
    }

    /// The header address, keeping this reference: [`StrCore::from_raw`] takes it back.
    #[inline]
    pub fn into_raw(self) -> *const u8 {
        let p = self.p.as_ptr() as *const u8;
        core::mem::forget(self);
        p
    }

    /// The reference [`StrCore::into_raw`] gave.
    ///
    /// # Safety
    /// `p` came from `into_raw`, and its reference is taken back once.
    #[inline]
    pub unsafe fn from_raw(p: *const u8) -> StrCore {
        StrCore { p: NonNull::new_unchecked(p as *mut Header) }
    }

    /// One more reference to the string at `p`, as cloning it gives.
    ///
    /// # Safety
    /// `p` came from `into_raw` and its string is live.
    #[inline]
    pub unsafe fn retain_raw(p: *const u8) {
        bump(&(*(p as *const Header)).strong);
    }
    /// Where the string is, which is the same for its clones.
    #[inline]
    pub fn address(&self) -> usize {
        self.p.as_ptr() as usize
    }

    #[inline]
    pub fn ptr_eq(a: &StrCore, b: &StrCore) -> bool {
        a.p == b.p
    }

    #[inline]
    pub fn strong_count(&self) -> usize {
        self.hdr().strong.get() as usize
    }

    /// Append in place when this is the ONLY reference and capacity suffices. Returns false
    /// (without modifying anything) otherwise — the caller copies. The unique-owner requirement
    /// is what makes the mutation invisible: no other handle can observe the content, and the
    /// caller must not hold a borrow of `self` across the call (enforced by `&mut self`).
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn append_in_place(&mut self, x: &[u8]) -> bool {
        self.append_parts_in_place(&[x])
    }

    /// Check ownership and capacity for the entire suffix before writing a byte.
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub(crate) fn append_parts_in_place(&mut self, parts: &[&[u8]]) -> bool {
        let Some(total) = Self::joined_len(self.len(), parts) else { return false };
        if total == self.hdr().len.get() { return true; }
        if self.strong_count() != 1 || total > (self.hdr().cap.get() & CAP_MASK) { return false; }
        // SAFETY: only flat buffers have spare room, and no other owner can observe the tail.
        unsafe { self.write_tail(parts, total) };
        true
    }

    /// Append in place what `fill` writes into the spare room, up to `most` bytes in all. False when it gives none
    /// or there is no such room, and then nothing has changed.
    #[inline]
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub(crate) fn append_with(&mut self, most: usize, fill: impl FnOnce(&mut Room<'_>) -> Option<()>) -> bool {
        let len = self.len();
        let end = ((self.hdr().cap.get() & CAP_MASK) as usize).min(most);
        if self.strong_count() != 1 || end <= len { return false; }
        // SAFETY: only flat buffers have spare room, and no other owner can observe the tail.
        let spare = unsafe {
            core::slice::from_raw_parts_mut(self.p.as_ptr().cast::<core::mem::MaybeUninit<u8>>().add(HDR + len), end - len)
        };
        let mut room = Room::new(spare);
        if fill(&mut room).is_none() { return false; }
        let (added, ascii) = (room.as_bytes().len(), room.is_ascii());
        self.hdr().len.set((len + added) as u32);
        self.hdr().spare.set(0);
        self.and_ascii(ascii);
        true
    }

    /// The content followed by `x`, with room for as much again but no more than `most` bytes, so that appending on
    /// and on copies every byte a few times at most. None when that is too large or memory ran out.
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub fn try_grown(&self, x: &[u8], most: usize) -> Option<StrCore> {
        self.try_grown_parts(&[x], most)
    }

    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    pub(crate) fn try_grown_parts(&self, parts: &[&[u8]], most: usize) -> Option<StrCore> {
        let total = Self::joined_len(self.len(), parts)?;
        let most = u32::try_from(most).unwrap_or(CAP_MASK).min(CAP_MASK);
        if total > most { return None; }
        if !self.try_flatten() { return None; }
        let mut grown = Self::try_alloc(self.as_bytes(), (total * 2).max(32).min(most))?;
        // SAFETY: this new flat buffer is large enough for the entire suffix.
        unsafe { grown.write_tail(parts, total) };
        Some(grown)
    }

    /// The header that holds this string's cached hash: its own, or a concatenation's flat
    /// buffer (built here).
    #[inline]
    fn hash_header(&self) -> &Header {
        #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
        if self.is_cons() {
            return unsafe { &*self.flat_buffer().as_ptr() };
        }
        self.hdr()
    }

    /// The seeded 31-bit hash of the content (at least [`HASH_MIN`]), cached in the header (see the module
    /// docs). Equal content hashes equally whatever the representation (flat, view or rope).
    #[inline]
    pub fn cached_hash(&self) -> u32 {
        let h = self.hash_header();
        let cached = h.spare.get();
        if cached != 0 && cached & OWN_HASH == 0 {
            return cached;
        }
        self.hash_slow(h)
    }

    /// The low 31 bits of what `make` gives for the content, cached as [`StrCore::cached_hash`] is. All
    /// strings that ever meet are asked with the same `make`.
    #[inline(always)]
    pub fn own_hash(&self, make: fn(&[u8]) -> u32) -> u32 {
        let h = self.hash_header();
        let cached = h.spare.get();
        if cached & OWN_HASH != 0 {
            return cached & !OWN_HASH;
        }
        self.own_hash_slow(h, make)
    }

    #[cold]
    #[inline(never)]
    fn own_hash_slow(&self, h: &Header, make: fn(&[u8]) -> u32) -> u32 {
        let v = StrCore::own_hash_of(self.as_bytes(), make);
        h.spare.set(v | OWN_HASH);
        v
    }

    /// [`StrCore::own_hash`] of a string with content `bytes`.
    #[inline]
    pub fn own_hash_of(bytes: &[u8], make: fn(&[u8]) -> u32) -> u32 {
        StrCore::own_hash_from(make(bytes))
    }

    /// [`StrCore::own_hash`] of a string whose content `make` gives `made` for.
    #[inline]
    pub const fn own_hash_from(made: u32) -> u32 {
        made & !OWN_HASH
    }

    /// The hash [`StrCore::cached_hash`] gives a string with content `bytes` (lookups by raw
    /// bytes without building a string).
    #[inline]
    pub fn hash_of(bytes: &[u8]) -> u32 {
        let full = lumen_common::fasthash::hash_bytes(bytes);
        ((full ^ (full >> 32)) as u32 & !OWN_HASH).max(HASH_MIN)
    }

    #[cold]
    fn hash_slow(&self, h: &Header) -> u32 {
        work::bytes(self.len());
        let v = StrCore::hash_of(self.as_bytes());
        h.spare.set(v);
        v
    }

    /// The cached hash if computed (0 otherwise), whichever it is; never flattens.
    #[inline]
    pub(super) fn hash_if_known(&self) -> u32 {
        #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
        if self.is_cons() {
            let c = unsafe { &*(self.p.as_ptr() as *const ConsHdr) };
            return c.flat.get().map_or(0, |f| unsafe { f.as_ref() }.spare.get());
        }
        self.hdr().spare.get()
    }

    /// `self + x` with growth capacity: used by the fused append ops when in-place didn't apply.
    /// Doubles (at least) so a rebuilt accumulator amortizes the next appends.
    #[cfg(feature = "hosted")]
    pub fn concat_grown(&self, x: &[u8]) -> StrCore {
        self.try_grown(x, MAX_LEN).expect("string too large or allocation failed")
    }

    /// Append the whole suffix with one capacity and ownership check.
    #[cfg(feature = "hosted")]
    pub(super) fn push_parts(&mut self, parts: &[&[u8]]) {
        if !self.append_parts_in_place(parts) {
            *self = self.try_grown_parts(parts, MAX_LEN).expect("string too large or allocation failed");
        }
    }
}

impl StrCore {
    #[inline(always)]
    pub(super) fn is_loose(&self) -> bool {
        self.hdr().strong.get().wrapping_sub(2) < STRONG_STICKY - 2
    }
    #[inline(always)]
    pub(super) fn give_back(&self) {
        let c = &self.hdr().strong;
        c.set(c.get() - 1);
    }
    #[inline(always)]
    pub(super) fn share(&self) {
        bump(&self.hdr().strong);
    }
}

impl Clone for StrCore {
    #[inline]
    fn clone(&self) -> StrCore {
        bump(&self.hdr().strong);
        StrCore { p: self.p }
    }
}

impl Drop for StrCore {
    #[inline]
    fn drop(&mut self) {
        let h = self.hdr();
        let s = h.strong.get();
        if s == 1 {
            let cap = h.cap.get();
            #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
            if cap & (VIEW | CONS) != 0 {
                unsafe { self.drop_indirect(cap) };
                return;
            }
            unsafe { dealloc(self.p.as_ptr() as *mut u8, layout(cap & CAP_MASK)) };
        } else if s != STRONG_STICKY {
            h.strong.set(s - 1);
        }
    }
}

#[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
/// Release one reference to each of `nodes`, freeing the ones that were the last and, for a
/// concatenation node, the references it held — iteratively, however deep the chain.
unsafe fn release_all<const N: usize>(nodes: [Option<NonNull<Header>>; N]) {
    // A drop cannot fail: when the pending list cannot grow, the unreached nodes leak.
    let mut stack: Vec<NonNull<Header>> = Vec::new();
    if stack.try_reserve(N).is_err() { return; }
    stack.extend(nodes.into_iter().flatten());
    while let Some(n) = stack.pop() {
        let h = n.as_ref();
        let strong = h.strong.get();
        if strong == STRONG_STICKY {
            continue;
        }
        if strong > 1 {
            h.strong.set(strong - 1);
            continue;
        }
        let cap = h.cap.get();
        if cap & CONS != 0 {
            let c = &*(n.as_ptr() as *const ConsHdr);
            let children = [c.left.take(), c.right.take(), c.flat.take()];
            if stack.try_reserve(3).is_ok() { stack.extend(children.into_iter().flatten()); }
            dealloc(n.as_ptr() as *mut u8, Layout::new::<ConsHdr>());
        } else {
            drop(StrCore { p: n });
        }
    }
}

#[inline(always)]
fn bump(c: &Cell<u32>) {
    let s = c.get();
    c.set(s + (s != STRONG_STICKY) as u32);
}

/// [`StrCore::cached_hash`] of the string whose header is at `a`.
///
/// # Safety
/// `a` is a live string's header.
pub unsafe extern "C" fn raw_hash(a: *const u8) -> u32 {
    core::mem::ManuallyDrop::new(StrCore::from_raw(a)).cached_hash()
}

/// Content equality; a rope compares its flattened bytes. Two known, different cached hashes
/// settle it without reading the bytes.
/// Whether the strings whose headers are at `a` and `b` hold the same bytes: 1 or 0 (for native
/// code).
///
/// # Safety
/// Both are headers of live strings ([`StrCore::into_raw`]); neither reference is taken.
pub unsafe extern "C" fn raw_eq(a: *const u8, b: *const u8) -> u32 {
    /// The longest strings whose hashes are left for native code to tell them apart next time.
    const HASHED: usize = 64;
    let (x, y) = (core::mem::ManuallyDrop::new(StrCore::from_raw(a)), core::mem::ManuallyDrop::new(StrCore::from_raw(b)));
    let same = *x == *y;
    if !same && x.len() == y.len() && x.len() <= HASHED {
        for s in [&x, &y] {
            if s.hash_if_known() == 0 {
                s.cached_hash();
            }
        }
    }
    same as u32
}

impl PartialEq for StrCore {
    fn eq(&self, other: &StrCore) -> bool {
        if StrCore::ptr_eq(self, other) {
            return true;
        }
        if self.len() != other.len() {
            return false;
        }
        let (a, b) = (self.hash_if_known(), other.hash_if_known());
        if a != 0 && b != 0 && a != b && (a ^ b) & OWN_HASH == 0 {
            return false;
        }
        work::bytes(self.len());
        lumen_common::scan::bytes_equal(self.as_bytes(), other.as_bytes())
    }
}
impl Eq for StrCore {}

/// Compact the roots only views still reference and that the views cover less than half of
/// (see the module docs); returns the bytes freed. The caller guarantees no slice borrowed from
/// a view is alive (it runs between host tasks).
#[cfg(feature = "hosted")]
pub fn compact_views() -> usize {
    let keys: Vec<usize> = with_roots(|r| {
        r.borrow()
            .iter()
            .filter(|(&k, e)| unsafe {
                let h = &*(k as *const Header);
                h.strong.get() as usize == e.views.len() && e.bytes < h.len.get() as u64 / 2
            })
            .map(|(&k, _)| k)
            .collect()
    });
    let mut freed = 0;
    for k in keys {
        let Some(mut e) = with_roots(|r| r.borrow_mut().remove(&k)) else {
            continue;
        };
        unsafe {
            let old = k as *mut Header;
            let base = (old as *const u8).add(HDR);
            let off = |v: &NonNull<ViewHdr>| (*v.as_ptr()).off as usize;
            // The used ranges, merged (views overlap: a line and its trimmed middle).
            let mut ranges: Vec<(usize, usize)> = e
                .views
                .iter()
                .map(|v| (off(v), off(v) + (*v.as_ptr()).h.len.get() as usize))
                .collect();
            ranges.sort_unstable();
            // (from, to, offset in the new buffer)
            let mut merged: Vec<(usize, usize, usize)> = Vec::new();
            let mut total = 0;
            for (a, b) in ranges {
                match merged.last_mut() {
                    Some(m) if a <= m.1 => {
                        if b > m.1 {
                            total += b - m.1;
                            m.1 = b;
                        }
                    }
                    _ => {
                        merged.push((a, b, total));
                        total += b - a;
                    }
                }
            }
            let new = StrCore::alloc(b"", total as u32);
            let nd = (new.p.as_ptr() as *mut u8).add(HDR);
            for &(a, b, at) in &merged {
                core::ptr::copy_nonoverlapping(base.add(a), nd.add(at), b - a);
            }
            let nh = new.hdr();
            nh.len.set(total as u32);
            nh.cap
                .set(total as u32 | ((*old).cap.get() & ASCII_HINT) | ROOT);
            nh.strong.set(e.views.len() as u32);
            for v in &e.views {
                let at = off(v);
                let m = merged[merged.partition_point(|m| m.0 <= at) - 1];
                (*v.as_ptr()).off = (m.2 + (at - m.0)) as u32;
                (*v.as_ptr()).root = new.p;
            }
            freed += (*old).len.get() as usize - total;
            dealloc(old as *mut u8, layout((*old).cap.get() & CAP_MASK));
            let nk = new.p.as_ptr() as usize;
            core::mem::forget(new);
            e.views.shrink_to_fit();
            e.bytes = e
                .views
                .iter()
                .map(|v| (*v.as_ptr()).h.len.get() as u64)
                .sum();
            with_roots(|r| r.borrow_mut().insert(nk, e));
        }
    }
    freed
}

/// `(roots, views, root bytes)` of the view registry (memory accounting and tests).
#[cfg(feature = "hosted")]
pub fn view_stats() -> (usize, usize, usize) {
    with_roots(|r| {
        let r = r.borrow();
        let views = r.values().map(|e| e.views.len()).sum();
        let bytes = r
            .keys()
            .map(|&k| unsafe { (*(k as *const Header)).len.get() as usize })
            .sum();
        (r.len(), views, bytes)
    })
}

#[cfg(feature = "hosted")]
#[cfg(test)]
impl StrCore {
    /// The raw `cap` word (flag bits included).
    pub(super) fn cap_word(&self) -> u32 {
        self.hdr().cap.get()
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn fallible_buffers_are_shared_and_compare_by_content() {
        let a = StrCore::try_from_bytes(b"a\0z").unwrap();
        let other = StrCore::try_concat(b"a\0", b"z").unwrap();
        let alias = a.clone();
        assert_eq!(alias.strong_count(), 2);
        assert!(StrCore::ptr_eq(&alias, &a));
        assert!(!StrCore::ptr_eq(&other, &a));
        assert_eq!(a.cached_hash(), other.cached_hash());
        assert!(a == other);
        drop(alias);
        assert_eq!(a.strong_count(), 1);
        assert!(StrCore::try_alloc(&[1, 2], 1).is_none());
        assert!(StrCore::try_alloc(&[], CAP_MASK + 1).is_none());
    }
}
