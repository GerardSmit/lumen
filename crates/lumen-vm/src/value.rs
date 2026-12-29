//! The value layout contract every language's `Value` enum follows, and 8-byte NaN-boxed slots
//! ([`Packed`]) generic over a per-language tag table ([`PackSpec`]). See docs/lumen-vm.md.
//!
//! # Layout contract
//!
//! A language's `Value` is 16 bytes: the tag byte at offset 0 and every payload at offset 8. On
//! 64-bit hosts that is `repr(u8)` with fixed discriminants (a `bool` then sits at byte 1); 32-bit
//! hosts use `repr(C, u8)`, whose payload union is aligned like `f64`, so 4-byte handles (and a
//! `bool`) also sit at byte 8. 32-bit x86 aligns `f64` to 4 only, so a language uses
//! `repr(C, u64, align(8))` there and the tag fills the first word. A little-endian 64-bit host may use `repr(C, u64)` instead: its
//! `bool` sits at byte 8, the tag fills its word, and moving a value never splits it unevenly. So it is with
//! `repr(u32)`, where the `bool` sits at byte 4, for a language with a payload of 12 bytes. Handles are one pointer wide and refcounted, so cloning one is a
//! count increment that returns the same pointer. Bytes 12..16 of a handle on a 32-bit host are
//! padding: read handles pointer-wide.
//!
//! A language states this with `unsafe impl VmValue` and checks it at compile time with
//! [`assert_value_layout!`](crate::assert_value_layout).
//!
//! # Packing
//!
//! A packed word is a number's raw bits (every NaN canonicalised to [`CANON_NAN`]) or a tag in
//! the top 16 bits over a 48-bit payload: nothing for an immediate, the `bool` in bit 0, or a
//! handle's address. A language lists its tags once with [`pack_spec!`](crate::pack_spec).

use alloc::vec::Vec;
use core::marker::PhantomData;
#[cfg(feature = "hosted")]
use crate::table::PackedVec;
use core::mem::{ManuallyDrop, MaybeUninit};

/// Size of every language's `Value`.
pub const VALUE_SIZE: usize = 16;
/// Offset of the tag byte in a `Value`.
pub const VALUE_TAG_OFFSET: usize = 0;
/// Offset of the f64 / handle payload in a `Value`.
pub const VALUE_PAYLOAD_OFFSET: usize = 8;
/// Offset of a `bool` payload's byte: byte 1 under 64-bit hosts' `repr(u8)`, the payload byte
/// under 32-bit hosts' `repr(C, u8)`.
#[cfg(target_pointer_width = "64")]
pub const VALUE_BOOL_OFFSET: usize = 1;
/// Offset of a `bool` payload's byte: byte 1 under 64-bit hosts' `repr(u8)`, the payload byte
/// under 32-bit hosts' `repr(C, u8)`.
#[cfg(not(target_pointer_width = "64"))]
pub const VALUE_BOOL_OFFSET: usize = 8;

/// The payload bits of a packed word.
pub const PAYLOAD_MASK: u64 = 0x0000_ffff_ffff_ffff;
/// The one NaN a packed number can hold.
pub const CANON_NAN: u64 = 0x7ff8_0000_0000_0000;
/// A packed tag is the word's top 16 bits.
pub const TAG_SHIFT: u32 = 48;

/// The `Value` layout as a JIT front end reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueLayoutInfo {
    pub size: usize,
    pub tag_offset: usize,
    pub payload_offset: usize,
    pub bool_offset: usize,
    /// Bytes of a handle payload (a pointer).
    pub handle_size: usize,
}

/// The layout every language's `Value` has on this target.
pub const VALUE_LAYOUT: ValueLayoutInfo = ValueLayoutInfo {
    size: VALUE_SIZE,
    tag_offset: VALUE_TAG_OFFSET,
    payload_offset: VALUE_PAYLOAD_OFFSET,
    bool_offset: VALUE_BOOL_OFFSET,
    handle_size: core::mem::size_of::<usize>(),
};

/// A language's packed-word encoding as a JIT front end reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackLayoutInfo {
    /// Bytes of a packed word.
    pub word_size: usize,
    pub payload_mask: u64,
    pub tag_shift: u32,
    pub canon_nan: u64,
    /// The word of an absent slot.
    pub hole: u64,
    /// Packed tag bits indexed by `Value` tag; 0 at the number tag.
    pub by_tag: &'static [u64],
    pub bool_tag: u8,
    pub num_tag: u8,
}

impl PackLayoutInfo {
    /// Whether every word but those of numbers is not a number as an F64.
    pub fn nans(&self) -> bool {
        let nan = |(t, &w): (usize, &u64)| t as u8 == self.num_tag || w == 0 || f64::from_bits(w).is_nan();
        self.word_size == 8 && self.by_tag.iter().enumerate().all(nan)
    }

    /// What twice the word of every number is below, and that of no other value.
    pub fn numbers_below(&self) -> u64 {
        ((self.canon_nan >> self.tag_shift) + 1) << (self.tag_shift + 1)
    }

    /// The tag of the value that `word` is of; none for the hole.
    pub fn tag_of(&self, word: u64) -> Option<u8> {
        if self.word_size != 8 {
            return None;
        }
        if word.wrapping_add(word) < self.numbers_below() {
            return Some(self.num_tag);
        }
        let head = word & !self.payload_mask;
        let mut of = self.by_tag.iter().enumerate().filter(|&(t, &w)| t as u8 != self.num_tag && w == head);
        let (tag, _) = of.next()?;
        (of.next().is_none() && head != self.hole).then_some(tag as u8)
    }

    /// The shift that leaves the tag bits of a word, and the most they are there, when words of one tag
    /// are above all others and all numbers.
    pub fn top(&self) -> Option<(u8, u64)> {
        let most = self.by_tag.iter().copied().max()?;
        let bits = most >> self.payload_mask.count_ones();
        let shift = u8::try_from(self.payload_mask.count_ones()).ok()?;
        // The numbers with a sign end where the least word that is none starts without its own.
        let least = self.by_tag.iter().copied().filter(|&w| w != 0).min()?;
        let one = self.by_tag.iter().filter(|&&w| w == most).count() == 1 && most != self.hole;
        (one && self.word_size == 8 && self.payload_mask.wrapping_add(1).is_power_of_two() && most >= least | 1 << 63).then_some((shift, bits))
    }

    /// The value tags (bit `t`) there are, if every one is below 64.
    pub fn tags(&self) -> Option<u64> {
        let all = self.by_tag.iter().enumerate().filter(|&(t, &w)| w != 0 || t as u8 == self.num_tag);
        (self.by_tag.len() <= 64).then(|| all.fold(0, |m, (t, _)| m | 1 << t))
    }

    /// The least tag bits of a word, shifted down, when a value tag is what the bits of its word are
    /// above them: the lowest three, and 8 for a word with a sign.
    pub fn first(&self) -> Option<u64> {
        let first = self.by_tag.iter().copied().filter(|&w| w != 0).min()? >> self.tag_shift;
        let is = |(t, &w): (usize, &u64)| {
            let x = (w >> self.tag_shift).wrapping_sub(first);
            w == 0 || (x & 7 | x >> 12) == t as u64
        };
        (self.word_size == 8 && self.tag_shift == 48 && self.by_tag.iter().enumerate().all(is)).then_some(first)
    }

    /// The least word of a value with a tag in `tags`, when no other word is above it.
    pub fn from(&self, tags: u64) -> Option<u64> {
        let of = |inside: bool| self.by_tag.iter().copied().enumerate().filter(move |&(t, w)| w != 0 && (t < 64 && tags >> t & 1 != 0) == inside);
        let least = of(true).map(|(_, w)| w).min()?;
        // Numbers with a sign end where the tags with one start.
        let signed = self.by_tag.iter().copied().filter(|&w| w != 0).min()? | 1 << 63;
        (self.word_size == 8 && least >= signed && of(false).all(|(_, w)| w < least)).then_some(least)
    }
}

/// A language's `Value` enum following the layout contract (see the module docs).
///
/// # Safety
/// The type is 16 bytes with the tag byte at offset 0 and every payload at offset 8 (a `bool` at
/// [`VALUE_BOOL_OFFSET`]); every handle payload is one pointer wide and its clone is a count
/// increment returning the same pointer; tag 0 is a variant without payload that needs no drop.
pub unsafe trait VmValue: Sized {
    /// The tag of the `bool` variant.
    const BOOL_TAG: u8;
    /// The offset of a `bool`'s byte: [`VALUE_BOOL_OFFSET`], 1 for a `repr(u8)` type and 4 for a
    /// `repr(u32)` type on a 32-bit host (its handles then need 8-byte alignment, see
    /// `heap::GcPayload::HandleAlign`), 4 for a `repr(u32)` type on others, or 8 for a `repr(C, u64)` type.
    const BOOL_OFFSET: usize = VALUE_BOOL_OFFSET;
}

/// Compile-time checks of the layout contract for a `Value` type: its size and alignment, a
/// number's payload at offset 8 and a `bool`'s byte at [`VALUE_BOOL_OFFSET`].
///
/// ```ignore
/// lumen_vm::assert_value_layout!(Value, num: Value::Num(-1.5), bool: Value::Bool(true));
/// ```
#[macro_export]
macro_rules! assert_value_layout {
    ($V:ty, num: $num:expr, bool: $bool:expr $(,)?) => {
        const _: () = {
            assert!(::core::mem::size_of::<$V>() == $crate::value::VALUE_SIZE);
            assert!(::core::mem::align_of::<$V>() == 8);
            // SAFETY: `$V` is 16 bytes (checked above); the probes only read initialised bytes.
            let (num, bool): ($V, $V) = ($num, $bool);
            let n =
                unsafe { ::core::mem::transmute::<$V, [::core::mem::MaybeUninit<u8>; 16]>(num) };
            let b =
                unsafe { ::core::mem::transmute::<$V, [::core::mem::MaybeUninit<u8>; 16]>(bool) };
            assert!($crate::value::probe_num(&n) == (-1.5f64).to_bits());
            let (tag, set) =
                $crate::value::probe_bool(&b, <$V as $crate::value::VmValue>::BOOL_OFFSET);
            assert!(tag == <$V as $crate::value::VmValue>::BOOL_TAG && set);
        };
    };
}

/// The payload word of a `Value` probe holding the number `-1.5` (see [`assert_value_layout!`]).
#[doc(hidden)]
pub const fn probe_num(bytes: &[MaybeUninit<u8>; 16]) -> u64 {
    let mut payload = [0; 8];
    let mut i = 0;
    while i < 8 {
        // SAFETY: a number's payload bytes are initialised.
        payload[i] = unsafe { bytes[VALUE_PAYLOAD_OFFSET + i].assume_init() };
        i += 1;
    }
    u64::from_ne_bytes(payload)
}

/// The tag and `bool` of a `Value` probe holding `true` (see [`assert_value_layout!`]).
#[doc(hidden)]
pub const fn probe_bool(bytes: &[MaybeUninit<u8>; 16], offset: usize) -> (u8, bool) {
    // SAFETY: the tag byte and a bool's byte are initialised.
    unsafe {
        (
            bytes[VALUE_TAG_OFFSET].assume_init(),
            bytes[offset].assume_init() == 1,
        )
    }
}

/// Put a packed pointer in the first pointer-width bytes of the native payload
/// word. On a big-endian 32-bit target those are the high four bytes.
#[inline(always)]
pub const fn handle_payload(word: u64) -> u64 {
    if cfg!(all(target_endian = "big", target_pointer_width = "32")) {
        word << 32
    } else {
        word
    }
}

/// An immediate `Value` from its tag in bits 0..8 (plus a `bool` at its place in that word, bit 8 when
/// it is in the payload) and native payload word. Use [`from_handle_words`] for a counted handle.
///
/// # Safety
/// `tag`/`payload` must spell a valid `V` without any pointer fields.
#[inline(always)]
pub unsafe fn from_words<V: VmValue>(tag: u64, payload: u64) -> V {
    const { assert!(core::mem::size_of::<V>() == VALUE_SIZE) };
    // A boolean beside the tag stays there; one in the payload moves over (only its tag has a
    // bit past the first byte). Both tags start at the lowest address.
    let (tag, payload) = if V::BOOL_OFFSET == VALUE_PAYLOAD_OFFSET {
        ((tag & 0xff).to_le(), payload | (tag >> 8).to_le())
    } else {
        (tag.to_le(), payload)
    };
    // One vector register: wherever the value is then stored (a returned `Value`, a push), it
    // is one 16-byte store. Two word stores make the next full-width load miss forwarding.
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::_mm_set_epi64x;
        core::mem::transmute_copy::<core::arch::x86_64::__m128i, V>(&_mm_set_epi64x(
            payload as i64,
            tag as i64,
        ))
    }
    #[cfg(not(target_arch = "x86_64"))]
    core::mem::transmute_copy::<[u64; 2], V>(&[tag, payload])
}

/// Construct a value with a counted pointer at the native payload offset.
///
/// # Safety
/// The tag and payload must encode a valid handle variant of `V`. Its
/// address was exposed by [`into_word`] and placed by [`handle_payload`].
/// The caller owns a reference or borrows one for a non-dropping view.
#[inline(always)]
pub unsafe fn from_handle_words<V: VmValue>(tag: u64, payload: u64) -> V {
    const { assert!(core::mem::size_of::<V>() == VALUE_SIZE) };
    #[cfg(all(target_endian = "big", target_pointer_width = "32"))]
    let payload = payload >> 32;
    let pointer = core::ptr::with_exposed_provenance_mut::<()>(payload as usize);
    // Transmuting integers to pointers would lose their provenance. Write
    // the recovered pointer as a pointer, including on 32-bit big endian.
    let mut out = MaybeUninit::<V>::zeroed();
    let bytes = out.as_mut_ptr().cast::<u8>();
    bytes.cast::<u64>().write(tag.to_le());
    bytes
        .add(VALUE_PAYLOAD_OFFSET)
        .cast::<*mut ()>()
        .write(pointer);
    out.assume_init()
}

/// Move the `Value` out of `*p` (leaving tag 0) with two word loads. JIT code stores a value's
/// tag and payload separately, and a single 16-byte reload of such a slot can't be
/// store-forwarded (see [`push`]); two 8-byte loads can.
///
/// # Safety
/// `p` must point to a valid, owned `V`.
#[inline(always)]
pub unsafe fn take_words<V: VmValue>(p: *mut V) -> V {
    const { assert!(core::mem::size_of::<V>() == VALUE_SIZE) };
    // Padding between the tag and payload need not be initialized.
    let w = p.cast::<MaybeUninit<u64>>();
    let (tag, payload) = (
        core::ptr::read_volatile(w),
        core::ptr::read_volatile(w.add(1)),
    );
    core::ptr::write_volatile(w, MaybeUninit::new(0));
    // Raw words already have the target's byte order and bool offset.
    core::mem::transmute_copy::<[MaybeUninit<u64>; 2], V>(&[tag, payload])
}

/// Copy the bits of `*from` over `*to`, whose old value the caller released. A load that spans two
/// earlier stores waits for both to retire, so the read takes the words one by one (however they
/// were written, each forwards), and the write is one store any later load forwards from.
///
/// # Safety
/// Both are valid for a `V`, which `*to` then holds without owning another reference.
#[inline(always)]
pub unsafe fn copy_words<V: VmValue>(from: *const V, to: *mut V) {
    const { assert!(core::mem::size_of::<V>() == VALUE_SIZE) };
    let w = from.cast::<MaybeUninit<u64>>();
    // A volatile read is not merged with its neighbour into one wide load.
    let (tag, payload) = (core::ptr::read_volatile(w), core::ptr::read_volatile(w.add(1)));
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::{_mm_set_epi64x, _mm_storeu_si128};
        _mm_storeu_si128(to.cast(), _mm_set_epi64x(payload.assume_init() as i64, tag.assume_init() as i64));
    }
    #[cfg(not(target_arch = "x86_64"))]
    to.cast::<[MaybeUninit<u64>; 2]>().write([tag, payload]);
}

/// `out.push(v)` as one full-width store. `Vec::push` keeps the value in a stack temporary
/// across its grow check and then copies it with one 16-byte load, which can't be forwarded
/// from the separate tag and payload stores that built it: every push stalls for the stores to
/// retire (about 7 ns). Moving the bits out first lets them stay in registers.
#[inline(always)]
pub fn push<V: VmValue>(out: &mut Vec<V>, v: V) {
    const { assert!(core::mem::size_of::<V>() == VALUE_SIZE) };
    // SAFETY: `V` is 16 bytes; the bits keep the value's ownership and are written back below.
    let bits: MaybeUninit<[u64; 2]> =
        unsafe { core::mem::transmute_copy::<V, MaybeUninit<[u64; 2]>>(&ManuallyDrop::new(v)) };
    if out.len() == out.capacity() {
        grow(out);
    }
    unsafe {
        let n = out.len();
        out.as_mut_ptr()
            .add(n)
            .cast::<MaybeUninit<[u64; 2]>>()
            .write(bits);
        out.set_len(n + 1);
    }
}

#[cold]
#[inline(never)]
fn grow<V>(out: &mut Vec<V>) {
    out.reserve(1);
}

/// A language's NaN-box tag table. Implement it with [`pack_spec!`](crate::pack_spec), which
/// writes every method below from the table.
///
/// # Safety
/// Every tag is a NaN pattern with an empty payload above [`CANON_NAN`] (so no number word is a
/// tag); `pack` moves a value's handle into its word and the other methods treat a handle word
/// as owning exactly that one reference.
pub unsafe trait PackSpec: Sized + 'static {
    type Value: VmValue;
    /// The word of an absent slot (a hole).
    const HOLE: u64;
    /// The encoding, for the JIT.
    const LAYOUT: PackLayoutInfo;
    /// A handle tag common in dense runs. Only a hint: each word is still checked.
    const RUN_TAG: Option<u64> = None;

    /// The word for `value`, taking ownership of its handle.
    fn pack(value: Self::Value) -> u64;
    /// Whether `tag` (a word's bits above the payload) is one of the table's tags.
    fn is_tag(tag: u64) -> bool;
    /// Whether `bits` holds a counted handle.
    fn is_handle(bits: u64) -> bool;
    /// Does the unpacked value itself contain a pointer? An encoding
    /// boxing immediates must exclude their auxiliary storage here.
    #[inline(always)]
    fn is_native_handle(bits: u64) -> bool {
        Self::is_handle(bits)
    }
    /// Borrowed native value words. The tag is in the low byte, any pointer
    /// is placed with [`handle_payload`]. This does not consume the slot.
    ///
    /// # Safety
    /// `bits` is a live word. Some encodings read auxiliary storage through
    /// the pointer in that word.
    unsafe fn value_words(bits: u64) -> (u64, u64);
    /// Move ownership to the resulting words. A packed representation with
    /// auxiliary storage can release it here after copying the value out.
    ///
    /// # Safety
    /// `bits` owns its handle and will not be used again.
    #[inline(always)]
    unsafe fn take_value_words(bits: u64) -> (u64, u64) {
        unsafe { Self::value_words(bits) }
    }
    /// The `Value` words of `bits` with the handle cloned for them.
    ///
    /// # Safety
    /// `bits` is a live word.
    unsafe fn clone_value_words(bits: u64) -> (u64, u64);
    /// One more reference to the handle in `bits`, if it holds one.
    ///
    /// # Safety
    /// `bits` is a live word.
    unsafe fn clone_handle(bits: u64);
    /// Release the handle in `bits`, if it holds one.
    ///
    /// # Safety
    /// `bits` owns its handle, which is not used again.
    unsafe fn drop_handle(bits: u64);

    /// The word of an object that no program sees and that has `elements`, for lists that borrow them. They come back
    /// where a language has no such thing.
    #[cfg(feature = "hosted")]
    fn keep(elements: PackedVec<Packed<Self>>) -> Result<Packed<Self>, PackedVec<Packed<Self>>> {
        Err(elements)
    }
    /// The elements that a word of [`Self::keep`] keeps, when nothing else has its handle.
    #[cfg(feature = "hosted")]
    fn kept_alone(_word: &mut Packed<Self>) -> Option<&mut PackedVec<Packed<Self>>> {
        None
    }
    /// How many elements the object in this word keeps.
    #[cfg(feature = "hosted")]
    fn keeps(_word: &Packed<Self>) -> usize {
        0
    }
}

/// An encoding that can borrow the bits of a value without creating a slot.
///
/// # Safety
/// Packing transfers existing bits without any auxiliary allocation, release
/// or change to the original handle. The borrowed word stays valid for the
/// lifetime of the value. Implemented automatically by [`pack_spec!`](crate::pack_spec).
pub unsafe trait DirectPack: PackSpec {}

/// The packed word of the number `v` (NaN canonicalised).
#[inline(always)]
pub fn num_word(v: f64) -> u64 {
    let bits = v.to_bits();
    // On freestanding targets the caller can enable FP exceptions. In
    // particular, a legacy MIPS FPU treats the usual quiet bit as signaling.
    // Packing arbitrary NaNs must not execute a floating-point comparison.
    let nan = if cfg!(feature = "hosted") {
        v.is_nan()
    } else {
        bits & 0x7fff_ffff_ffff_ffff > f64::INFINITY.to_bits()
    };
    if nan {
        CANON_NAN
    } else {
        bits
    }
}

/// Binary64 collection keys compare both zero signs and all NaN payloads
/// equal. Keep the low-level operation free of floating-point comparisons
/// on freestanding targets, including the legacy MIPS NaN convention.
#[cfg(any(feature = "hosted", feature = "aot-number-map"))]
#[inline(always)]
pub fn number_key(v: f64) -> u64 {
    let bits = num_word(v);
    if bits << 1 == 0 { 0 } else { bits }
}

/// The payload word of a one-pointer handle, taking ownership of it. Every handle is one pointer
/// (on 32-bit hosts it may be 8 bytes with the pointer first, see heap::GcPayload::HandleAlign)
/// and its address fits the 48-bit payload (user-space pointers on every supported target).
///
/// # Safety
/// `T` is a one-pointer handle.
#[inline(always)]
pub unsafe fn into_word<T>(value: T) -> u64 {
    const { assert!(handle_sized::<T>()) };
    let ptr = core::mem::transmute_copy::<T, *mut ()>(&ManuallyDrop::new(value));
    let word = ptr.expose_provenance() as u64;
    debug_assert_eq!(
        word & !PAYLOAD_MASK,
        0,
        "pointer does not fit NaN-box payload"
    );
    word
}

/// The payload of `bits` as a `T` the caller takes ownership of.
///
/// # Safety
/// `bits` holds a `T` handle.
#[inline(always)]
pub unsafe fn read_word<T>(bits: u64) -> T {
    const { assert!(handle_sized::<T>()) };
    let ptr = core::ptr::with_exposed_provenance_mut::<()>((bits & PAYLOAD_MASK) as usize);
    if core::mem::size_of::<T>() == core::mem::size_of::<usize>() {
        return core::mem::transmute_copy::<*mut (), T>(&ptr);
    }
    let mut out = core::mem::MaybeUninit::<T>::zeroed();
    out.as_mut_ptr().cast::<*mut ()>().write(ptr);
    out.assume_init()
}

const fn handle_sized<T>() -> bool {
    let n = core::mem::size_of::<T>();
    n == core::mem::size_of::<usize>() || (cfg!(not(target_pointer_width = "64")) && n == 8)
}

/// A clone of the `T` handle in `bits`.
///
/// # Safety
/// `bits` holds a live `T` handle.
#[inline(always)]
pub unsafe fn clone_word<T: Clone>(bits: u64) -> T {
    let value = ManuallyDrop::new(read_word::<T>(bits));
    T::clone(&value)
}

/// The `T` handle in `bits` after a refcount increment, as its bit pattern (owned by the caller).
///
/// # Safety
/// `bits` holds a live `T` handle.
#[inline(always)]
pub unsafe fn clone_bits<T: Clone>(bits: u64) -> u64 {
    into_word(clone_word::<T>(bits))
}

/// Release the `T` handle in `bits`.
///
/// # Safety
/// `bits` owns a `T` handle, which is not used again.
#[inline(always)]
pub unsafe fn drop_word<T>(bits: u64) {
    drop(read_word::<T>(bits));
}

/// Whether `bits` has one of the [`valid_tags`] and so is no number.
#[doc(hidden)]
#[inline(always)]
pub const fn is_tagged(bits: u64) -> bool {
    bits << 1 >= (CANON_NAN + (1 << TAG_SHIFT)) << 1
}

/// Whether `tags` is a valid tag set: NaN patterns with an empty payload above [`CANON_NAN`],
/// pairwise distinct.
pub const fn valid_tags(tags: &[u64]) -> bool {
    let mut i = 0;
    while i < tags.len() {
        let t = tags[i];
        if t & PAYLOAD_MASK != 0 || (t >> TAG_SHIFT) & 0x7fff <= CANON_NAN >> TAG_SHIFT {
            return false;
        }
        let mut j = i + 1;
        while j < tags.len() {
            if tags[j] == t {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// Packed tags indexed by `Value` tag (0 where none), from `(value tag, packed tag)` pairs.
#[doc(hidden)]
pub const fn tags_by_value_tag<const N: usize>(pairs: &[(u8, u64)]) -> [u64; N] {
    let mut out = [0u64; N];
    let mut i = 0;
    while i < pairs.len() {
        out[pairs[i].0 as usize] = pairs[i].1;
        i += 1;
    }
    out
}

/// One more than the largest `Value` tag in `tags`.
#[doc(hidden)]
pub const fn tag_count(tags: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < tags.len() {
        if tags[i] as usize >= n {
            n = tags[i] as usize + 1;
        }
        i += 1;
    }
    n
}

/// Declare a language's NaN-box tag table: an uninhabited marker type implementing
/// [`PackSpec`] for its `Value` enum. Every variant appears exactly once (the generated
/// matches are exhaustive), with its `Value` tag and, except for the number, its packed tag
/// (a constant path, used as a match pattern).
///
/// ```ignore
/// lumen_vm::pack_spec! {
///     pub(crate) enum JsPack for Value {
///         hole: PACK_EMPTY,
///         immediates: { Undefined = 0 => PACK_UNDEFINED, Empty = 1 => PACK_EMPTY },
///         bool: Bool = 3 => PACK_BOOL,
///         number: Num = 4,
///         handles: { Str(LStr) = 6 => PACK_STR, Obj(Gc) = 8 => PACK_OBJ },
///         // Optional: a faster test equivalent to "the tag is a handle tag".
///         is_handle: |bits| { ... },
///         // Optional: keep one common type's count operation in the dense copy loop.
///         run_tag: PACK_OBJ,
///     }
/// }
/// ```
#[macro_export]
macro_rules! pack_spec {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident for $V:ident {
            hole: $hole:path,
            immediates: { $( $imm:ident = $imm_tag:literal => $imm_pack:path ),* $(,)? },
            bool: $bool:ident = $bool_tag:literal => $bool_pack:path,
            number: $num:ident = $num_tag:literal,
            handles: { $( $h:ident($T:ty) = $h_tag:literal => $h_pack:path ),* $(,)? }
            $(, is_handle: |$b:ident| $is_handle:block )?
            $(, run_tag: $run_tag:path )?
            $(, keeps: $keeps:ident )?
            $(,)?
        }
    ) => {
        $(#[$meta])*
        $vis enum $name {}

        impl $name {
            const TAG_COUNT: usize =
                $crate::value::tag_count(&[$($imm_tag,)* $bool_tag, $num_tag, $($h_tag,)*]);
            /// Packed tags indexed by `Value` tag (0 at the number tag).
            $vis const BY_TAG: [u64; $name::TAG_COUNT] = $crate::value::tags_by_value_tag(&[
                $(($imm_tag, $imm_pack),)* ($bool_tag, $bool_pack), $(($h_tag, $h_pack),)*
            ]);
        }

        const _: () = {
            assert!($crate::value::valid_tags(&[$($imm_pack,)* $bool_pack, $($h_pack,)*]));
            assert!($bool_tag == <$V as $crate::value::VmValue>::BOOL_TAG);
            assert!($name::TAG_COUNT <= 64);
        };

        // Every variant below is an immediate or a direct handle.
        unsafe impl $crate::value::DirectPack for $name {}

        unsafe impl $crate::value::PackSpec for $name {
            type Value = $V;
            const HOLE: u64 = $hole;
            $( const RUN_TAG: Option<u64> = Some($run_tag); )?
            const LAYOUT: $crate::value::PackLayoutInfo = $crate::value::PackLayoutInfo {
                word_size: 8,
                payload_mask: $crate::value::PAYLOAD_MASK,
                tag_shift: $crate::value::TAG_SHIFT,
                canon_nan: $crate::value::CANON_NAN,
                hole: $hole,
                by_tag: &$name::BY_TAG,
                bool_tag: $bool_tag,
                num_tag: $num_tag,
            };

            #[inline(always)]
            fn pack(value: $V) -> u64 {
                match value {
                    $( $V::$imm => $imm_pack, )*
                    $V::$bool(v) => $bool_pack | v as u64,
                    $V::$num(v) => $crate::value::num_word(v),
                    $( $V::$h(v) => $h_pack | unsafe { $crate::value::into_word::<$T>(v) }, )*
                }
            }

            #[inline(always)]
            fn is_tag(tag: u64) -> bool {
                matches!(tag, $($imm_pack |)* $bool_pack $(| $h_pack)*)
            }

            #[inline(always)]
            #[allow(unreachable_code)]
            fn is_handle(bits: u64) -> bool {
                $( let $b = bits; return $is_handle; )?
                matches!(bits & !$crate::value::PAYLOAD_MASK, $($h_pack)|*)
            }

            #[inline(always)]
            unsafe fn value_words(bits: u64) -> (u64, u64) {
                if !$crate::value::is_tagged(bits) {
                    return ($num_tag, bits);
                }
                match bits & !$crate::value::PAYLOAD_MASK {
                    $( $imm_pack => ($imm_tag, 0), )*
                    $bool_pack => ($bool_tag | (bits & 1) << 8, 0),
                    $( $h_pack => ($h_tag, $crate::value::handle_payload(bits & $crate::value::PAYLOAD_MASK)), )*
                    _ => ($num_tag, bits),
                }
            }

            #[inline(always)]
            unsafe fn clone_value_words(bits: u64) -> (u64, u64) {
                if !$crate::value::is_tagged(bits) {
                    return ($num_tag, bits);
                }
                match bits & !$crate::value::PAYLOAD_MASK {
                    $( $imm_pack => ($imm_tag, 0), )*
                    $bool_pack => ($bool_tag | (bits & 1) << 8, 0),
                    $( $h_pack => ($h_tag, $crate::value::handle_payload(unsafe { $crate::value::clone_bits::<$T>(bits) })), )*
                    _ => ($num_tag, bits),
                }
            }

            #[inline(always)]
            unsafe fn clone_handle(bits: u64) {
                match bits & !$crate::value::PAYLOAD_MASK {
                    $( $h_pack => ::core::mem::forget(unsafe {
                        $crate::value::clone_word::<$T>(bits)
                    }), )*
                    _ => {}
                }
            }

            #[inline(always)]
            unsafe fn drop_handle(bits: u64) {
                match bits & !$crate::value::PAYLOAD_MASK {
                    $( $h_pack => unsafe { $crate::value::drop_word::<$T>(bits) }, )*
                    _ => {}
                }
            }

            $(
            fn keep(elements: $crate::table::PackedVec<$crate::value::Packed<Self>>) -> Result<$crate::value::Packed<Self>, $crate::table::PackedVec<$crate::value::Packed<Self>>> {
                Ok($keeps::keep(elements))
            }
            fn kept_alone(word: &mut $crate::value::Packed<Self>) -> Option<&mut $crate::table::PackedVec<$crate::value::Packed<Self>>> {
                $keeps::kept_alone(word)
            }
            fn keeps(word: &$crate::value::Packed<Self>) -> usize {
                $keeps::keeps(word)
            }
            )?
        }
    };
}

/// An 8-byte NaN-boxed value: a number's bits or a tagged immediate / handle (see [`PackSpec`]).
/// It owns its handle. Dropping the word releases it and cloning counts a
/// reference. Preserve the value's thread restrictions even in packed form.
#[repr(transparent)]
pub struct Packed<P: PackSpec>(u64, PhantomData<P::Value>);

impl<P: PackSpec> Packed<P> {
    /// Decode words returned by the same live pack specification.
    #[inline(always)]
    unsafe fn decode(bits: u64, tag: u64, payload: u64) -> P::Value {
        if P::is_native_handle(bits) {
            from_handle_words(tag, payload)
        } else {
            from_words(tag, payload)
        }
    }

    /// The word `bits`, taking over the handle it holds.
    ///
    /// # Safety
    /// `bits` is a valid word for `P` that owns its handle (or holds none).
    #[inline(always)]
    pub const unsafe fn from_bits(bits: u64) -> Self {
        Packed(bits, PhantomData)
    }

    #[inline(always)]
    pub fn pack(value: P::Value) -> Self {
        Packed(P::pack(value), PhantomData)
    }

    /// The bits above the payload (a tag, or a number's top bits).
    #[inline(always)]
    pub fn tag(&self) -> u64 {
        self.0 & !PAYLOAD_MASK
    }

    #[inline(always)]
    pub fn payload(&self) -> u64 {
        self.0 & PAYLOAD_MASK
    }

    #[inline(always)]
    pub fn bits(&self) -> u64 {
        self.0
    }

    /// The number held, if any (no handle is touched).
    #[inline(always)]
    pub fn as_num(&self) -> Option<f64> {
        // num_word canonicalizes NaNs. valid_tags requires every immediate
        // and handle to be above that boundary for either sign. A packed
        // record can therefore check each coordinate with one comparison.
        let number = (self.0 >> TAG_SHIFT) & 0x7fff <= CANON_NAN >> TAG_SHIFT;
        debug_assert_eq!(number, !P::is_tag(self.tag()));
        number.then(|| f64::from_bits(self.0))
    }

    /// The handle held under `tag`, borrowed (no refcount traffic).
    ///
    /// # Safety
    /// `tag` is a handle tag of `P` whose handles are `T`s.
    #[inline(always)]
    pub unsafe fn handle<T>(&self, tag: u64) -> Option<ManuallyDrop<T>> {
        (self.tag() == tag).then(|| ManuallyDrop::new(read_word::<T>(self.0)))
    }

    /// Whether this holds exactly the handle word `word` under `tag` (no refcount traffic).
    #[inline(always)]
    pub fn holds_word(&self, tag: u64, word: u64) -> bool {
        self.tag() == tag && self.0 & PAYLOAD_MASK == word
    }

    /// The value, its handle cloned.
    #[inline(always)]
    pub fn unpack(&self) -> P::Value {
        // Built as two words and converted at once: a per-variant enum construction stores
        // the tag byte and the payload separately into a temporary, and the 16-byte copy out
        // of it then stalls on store forwarding (see `push`).
        // SAFETY: the words spell a valid value (see `PackSpec`) owning the cloned handle.
        unsafe {
            let (tag, payload) = P::clone_value_words(self.0);
            Self::decode(self.0, tag, payload)
        }
    }

    /// Consume the packed owner without a refcount round trip. Handle payload bits become the
    /// returned value's ownership; `ManuallyDrop` keeps this word from releasing them.
    #[inline(always)]
    pub fn into_value(self) -> P::Value {
        let this = ManuallyDrop::new(self);
        // SAFETY: as `unpack`; the payload's ownership moves out of `this`.
        unsafe {
            let (tag, payload) = P::take_value_words(this.0);
            Self::decode(this.0, tag, payload)
        }
    }

    /// Whether this is the hole word.
    #[inline(always)]
    pub fn is_hole(&self) -> bool {
        self.0 == P::HOLE
    }

    /// Whether dropping this word releases a handle.
    #[inline(always)]
    pub fn needs_drop(&self) -> bool {
        P::is_handle(self.0)
    }

    /// The word `pack` would produce for `value`, leaving `value` the owner of its handle.
    #[inline(always)]
    pub fn bits_of(value: &P::Value) -> u64
    where
        P: DirectPack,
    {
        // SAFETY: `pack` moves the bitwise copy's handle into the word without a refcount
        // change, and `ManuallyDrop` keeps that duplicate from being released.
        ManuallyDrop::new(Self::pack(unsafe { core::ptr::read(value) })).0
    }

    /// A `Value` view of this slot that borrows its handle rather than counting a reference.
    #[inline(always)]
    pub fn get(&self) -> PackedRef<'_, P> {
        // SAFETY: this live slot owns its encoded representation.
        let (tag, payload) = unsafe { P::value_words(self.0) };
        // SAFETY: the live slot retains ownership for the view's lifetime.
        PackedRef(
            ManuallyDrop::new(unsafe { Self::decode(self.0, tag, payload) }),
            PhantomData,
        )
    }

    /// Drop the word, in place.
    #[inline(always)]
    pub fn release(self) {
        // SAFETY: this word owns its handle, and is not dropped again.
        unsafe { P::drop_handle(ManuallyDrop::new(self).0) }
    }

    /// Not in place, so that the test before it is, wherever a word is dropped.
    #[inline(never)]
    fn drop_ref(&mut self) {
        // SAFETY: this word owns its handle and is being dropped.
        unsafe { P::drop_handle(self.0) }
    }
}

impl<P: PackSpec> Clone for Packed<P> {
    /// The same bits, after the payload handle's refcount increment (if it has one).
    #[inline(always)]
    fn clone(&self) -> Self {
        // SAFETY: the word is live.
        unsafe { P::clone_handle(self.0) };
        Packed(self.0, PhantomData)
    }
}

impl<P: PackSpec> Drop for Packed<P> {
    #[inline(always)]
    fn drop(&mut self) {
        if !P::is_handle(self.0) {
            return;
        }
        self.drop_ref();
    }
}

/// See [`Packed::get`]. Cloning through the `Deref` counts a reference as usual.
pub struct PackedRef<'a, P: PackSpec>(ManuallyDrop<P::Value>, PhantomData<&'a Packed<P>>);

impl<P: PackSpec> core::ops::Deref for PackedRef<'_, P> {
    type Target = P::Value;
    #[inline(always)]
    fn deref(&self) -> &P::Value {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::rc::Rc;
    use alloc::string::{String, ToString};

    // Exercise both the pointer-sized string and a padded handle. The
    // latter keeps the union at offset 8 even on 32-bit x86 SysV.
    #[derive(Clone, Debug)]
    #[repr(C, align(8))]
    struct Aligned(Rc<Vec<i32>>);

    #[derive(Clone, Debug, Default)]
    #[cfg_attr(target_pointer_width = "64", repr(u8))]
    #[cfg_attr(not(target_pointer_width = "64"), repr(C, u8))]
    enum Toy {
        #[default]
        Nil = 0,
        Hole = 1,
        Bool(bool) = 2,
        Num(f64) = 3,
        Str(Rc<String>) = 4,
        Obj(Aligned) = 5,
    }

    unsafe impl VmValue for Toy {
        const BOOL_TAG: u8 = 2;
    }

    crate::assert_value_layout!(Toy, num: Toy::Num(-1.5), bool: Toy::Bool(true));

    const T_NIL: u64 = 0x7ff9_0000_0000_0000;
    const T_HOLE: u64 = 0x7ffa_0000_0000_0000;
    const T_BOOL: u64 = 0x7ffb_0000_0000_0000;
    const T_STR: u64 = 0x7ffc_0000_0000_0000;
    const T_OBJ: u64 = 0xfffa_0000_0000_0000;

    crate::pack_spec! {
        enum ToyPack for Toy {
            hole: T_HOLE,
            immediates: { Nil = 0 => T_NIL, Hole = 1 => T_HOLE },
            bool: Bool = 2 => T_BOOL,
            number: Num = 3,
            handles: { Str(Rc<String>) = 4 => T_STR, Obj(Aligned) = 5 => T_OBJ },
        }
    }

    // The same table with a hand-written handle test.
    crate::pack_spec! {
        enum ToyFast for Toy {
            hole: T_HOLE,
            immediates: { Nil = 0 => T_NIL, Hole = 1 => T_HOLE },
            bool: Bool = 2 => T_BOOL,
            number: Num = 3,
            handles: { Str(Rc<String>) = 4 => T_STR, Obj(Aligned) = 5 => T_OBJ },
            is_handle: |bits| { bits >> 48 == T_STR >> 48 || bits >> 48 == T_OBJ >> 48 },
        }
    }

    type P = Packed<ToyPack>;

    fn same(a: &Toy, b: &Toy) -> bool {
        match (a, b) {
            (Toy::Nil, Toy::Nil) | (Toy::Hole, Toy::Hole) => true,
            (Toy::Bool(x), Toy::Bool(y)) => x == y,
            (Toy::Num(x), Toy::Num(y)) => x.to_bits() == y.to_bits(),
            (Toy::Str(x), Toy::Str(y)) => Rc::ptr_eq(x, y),
            (Toy::Obj(x), Toy::Obj(y)) => Rc::ptr_eq(&x.0, &y.0),
            _ => false,
        }
    }

    fn samples(s: &Rc<String>, o: &Rc<Vec<i32>>) -> Vec<Toy> {
        vec![
            Toy::Nil,
            Toy::Hole,
            Toy::Bool(false),
            Toy::Bool(true),
            Toy::Num(0.0),
            Toy::Num(-0.0),
            Toy::Num(42.5),
            Toy::Num(f64::INFINITY),
            Toy::Num(f64::NEG_INFINITY),
            Toy::Num(f64::MIN_POSITIVE),
            Toy::Str(s.clone()),
            Toy::Obj(Aligned(o.clone())),
        ]
    }

    fn round_trips<S: DirectPack<Value = Toy>>() {
        let s = Rc::new("s".to_string());
        let o = Rc::new(vec![1, 2]);
        assert_eq!(std::mem::size_of::<Packed<S>>(), 8);
        for v in samples(&s, &o) {
            let p = Packed::<S>::pack(v.clone());
            assert!(same(&p.unpack(), &v));
            assert!(same(&p.get(), &v));
            assert_eq!(Packed::<S>::bits_of(&v), p.bits());
            assert_eq!(p.needs_drop(), matches!(v, Toy::Str(_) | Toy::Obj(_)));
            assert_eq!(p.is_hole(), matches!(v, Toy::Hole));
            match v {
                Toy::Num(n) => assert_eq!(p.as_num().map(f64::to_bits), Some(n.to_bits())),
                _ => assert_eq!(p.as_num(), None),
            }
            assert!(same(&p.into_value(), &v));
        }
        assert_eq!(Rc::strong_count(&s), 1);
        assert_eq!(Rc::strong_count(&o), 1);
    }

    #[test]
    fn every_tag_round_trips() {
        round_trips::<ToyPack>();
        round_trips::<ToyFast>();
    }

    #[test]
    fn tag_words() {
        assert_eq!(P::pack(Toy::Nil).bits(), T_NIL);
        assert_eq!(P::pack(Toy::Hole).bits(), T_HOLE);
        assert_eq!(P::pack(Toy::Bool(true)).bits(), T_BOOL | 1);
        assert_eq!(P::pack(Toy::Bool(false)).bits(), T_BOOL);
        let o = Rc::new(vec![]);
        let p = P::pack(Toy::Obj(Aligned(o.clone())));
        assert_eq!(p.tag(), T_OBJ);
        let word = unsafe { std::mem::transmute_copy::<Rc<Vec<i32>>, *mut ()>(&o) }.addr() as u64;
        assert_eq!(p.payload(), word);
        assert!(p.holds_word(T_OBJ, word));
        assert!(!p.holds_word(T_STR, word));
        let h = unsafe { p.handle::<Aligned>(T_OBJ) }.unwrap();
        assert!(Rc::ptr_eq(&h.0, &o));
        assert!(unsafe { p.handle::<Rc<String>>(T_STR) }.is_none());
        assert_eq!(Rc::strong_count(&o), 2);
    }

    #[test]
    fn packed_number_cutoff_covers_both_signs() {
        for high in 0..=u16::MAX {
            for low in [0, PAYLOAD_MASK] {
                let n = f64::from_bits((u64::from(high) << TAG_SHIFT) | low);
                let word = P::pack(Toy::Num(n));
                assert_eq!(word.as_num().map(f64::to_bits), Some(num_word(n)));
            }
        }
    }

    #[test]
    fn nan_is_canonical() {
        for n in [
            f64::NAN,
            -f64::NAN,
            f64::from_bits(0x7ff0_0000_0000_0001),
            f64::from_bits(0xfff9_0000_0000_0000),
            f64::from_bits(0x7ffc_dead_beef_0001),
            f64::from_bits(0xffff_ffff_ffff_ffff),
        ] {
            let p = P::pack(Toy::Num(n));
            assert_eq!(p.bits(), CANON_NAN);
            assert!(!p.needs_drop());
            assert!(p.as_num().unwrap().is_nan());
            assert!(matches!(p.into_value(), Toy::Num(x) if x.to_bits() == CANON_NAN));
        }
        assert_eq!(P::pack(Toy::Num(-0.0)).bits(), (-0.0f64).to_bits());
    }

    #[test]
    fn handle_counts() {
        let s = Rc::new("x".to_string());
        let p = P::pack(Toy::Str(s.clone()));
        assert_eq!(Rc::strong_count(&s), 2);
        let q = p.clone();
        assert_eq!(Rc::strong_count(&s), 3);
        let v = q.unpack();
        assert_eq!(Rc::strong_count(&s), 4);
        {
            let view = q.get();
            assert!(matches!(&*view, Toy::Str(x) if Rc::ptr_eq(x, &s)));
            assert_eq!(Rc::strong_count(&s), 4);
        }
        assert_eq!(Rc::strong_count(&s), 4);
        let w = q.into_value();
        assert_eq!(Rc::strong_count(&s), 4);
        drop((v, w));
        assert_eq!(Rc::strong_count(&s), 2);
        let bits = P::bits_of(&Toy::Str(s.clone()));
        assert_eq!(bits, p.bits());
        assert_eq!(Rc::strong_count(&s), 2);
        drop(p);
        assert_eq!(Rc::strong_count(&s), 1);
        let r = unsafe { P::from_bits(P::pack(Toy::Str(s.clone())).into_bits_for_test()) };
        assert_eq!(Rc::strong_count(&s), 2);
        drop(r);
        assert_eq!(Rc::strong_count(&s), 1);
    }

    impl<S: PackSpec> Packed<S> {
        fn into_bits_for_test(self) -> u64 {
            ManuallyDrop::new(self).0
        }
    }

    #[test]
    fn word_helpers() {
        let s = Rc::new("w".to_string());
        let v: Toy = unsafe { from_handle_words(4, handle_payload(into_word(s.clone()))) };
        assert!(matches!(&v, Toy::Str(x) if Rc::ptr_eq(x, &s)));
        let b: Toy = unsafe { from_words(2 | 1 << 8, 0) };
        assert!(matches!(b, Toy::Bool(true)));
        let n: Toy = unsafe { from_words(3, 2.5f64.to_bits()) };
        assert!(matches!(n, Toy::Num(x) if x == 2.5));
        let mut out = Vec::new();
        push(&mut out, v);
        push(&mut out, b);
        for i in 0..20 {
            push(&mut out, Toy::Num(i as f64));
        }
        assert_eq!(out.len(), 22);
        assert_eq!(Rc::strong_count(&s), 2);
        let taken = unsafe { take_words(&mut out[0]) };
        assert!(matches!(out[0], Toy::Nil));
        assert!(matches!(&taken, Toy::Str(x) if Rc::ptr_eq(x, &s)));
        let t = unsafe { take_words(&mut out[1]) };
        assert!(matches!(t, Toy::Bool(true)));
        drop((taken, out));
        assert_eq!(Rc::strong_count(&s), 1);
    }

    #[test]
    fn layout_info() {
        let l = <ToyPack as PackSpec>::LAYOUT;
        assert_eq!(l.by_tag, &[T_NIL, T_HOLE, T_BOOL, 0, T_STR, T_OBJ]);
        assert_eq!((l.bool_tag, l.num_tag, l.hole), (2, 3, T_HOLE));
        assert_eq!(
            (l.payload_mask, l.canon_nan, l.word_size),
            (PAYLOAD_MASK, CANON_NAN, 8)
        );
        assert_eq!(VALUE_LAYOUT.size, std::mem::size_of::<Toy>());
        assert!(valid_tags(&[T_NIL, T_HOLE, T_BOOL, T_STR, T_OBJ]));
        assert!(!valid_tags(&[CANON_NAN]));
        assert!(!valid_tags(&[0x7ff0_0000_0000_0000]));
        assert!(!valid_tags(&[T_NIL, T_NIL]));
        assert!(!valid_tags(&[T_NIL | 1]));
        assert!(!valid_tags(&[0xfff8_0000_0000_0000]));
    }
}
