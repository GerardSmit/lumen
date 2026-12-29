//! The Luau value: the shared layout contract (16 bytes, tag at 0, payload at 8; see
//! `lumen_vm::value`), plus the NaN-boxed slot encoding ([`LuauPack`]) of the table array part.

use crate::obj::Obj;
use lumen_vm::heap::{Gc, GcBox, STRONG_STICKY};
use lumen_vm::string::ByteStr;
use lumen_vm::value::{handle_payload, num_word, PackLayoutInfo, PackSpec, Packed, CANON_NAN, PAYLOAD_MASK, TAG_SHIFT};
use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::rc::Rc;

/// Luau's 3-component `vector` (f32). `z` comes first so that `x` / `y` are the payload word at
/// offset 8 and `z` fills bytes 4..8 of the tag word.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Vec3 {
    pub z: f32,
    pub x: f32,
    pub y: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Vec3 {
        Vec3 { z, x, y }
    }
    pub fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
    pub fn from_array(a: [f32; 3]) -> Vec3 {
        Vec3::new(a[0], a[1], a[2])
    }
    pub fn map(self, f: impl Fn(f32) -> f32) -> Vec3 {
        Vec3::new(f(self.x), f(self.y), f(self.z))
    }
    pub fn zip(self, o: Vec3, f: impl Fn(f32, f32) -> f32) -> Vec3 {
        Vec3::new(f(self.x, o.x), f(self.y, o.y), f(self.z, o.z))
    }
    pub fn has_nan(self) -> bool {
        self.x.is_nan() || self.y.is_nan() || self.z.is_nan()
    }
}

/// A Luau value. Object variants share one handle type ([`Gc<Obj>`]); the variant says which
/// payload kind the object holds.
///
/// The tag has four bytes, like a vector's `z` behind it, so that what moves a value does so in pieces of
/// that size: with a tag of one byte they are uneven, and reading them back at once has to wait. The tag is
/// in the first byte, so a big-endian host has only that.
#[derive(Default)]
#[cfg_attr(target_endian = "little", repr(u32))]
#[cfg_attr(target_endian = "big", repr(u8))]
pub enum Value {
    #[default]
    Nil = 0,
    Bool(bool) = 1,
    Num(f64) = 2,
    Vector(Vec3) = 3,
    Str(ByteStr) = 4,
    Table(Gc<Obj>) = 5,
    Function(Gc<Obj>) = 6,
    Userdata(Gc<Obj>) = 7,
    /// A light userdata: its tag (Luau's `lua_pushlightuserdatatagged`) and pointer.
    LightUserdata(u8, usize) = 8,
    Thread(Gc<Obj>) = 9,
    Buffer(Gc<Obj>) = 10,
    /// A class object (`class` declarations).
    Class(Gc<Obj>) = 11,
    /// An instance of a class.
    Object(Gc<Obj>) = 12,
}

// SAFETY: 16 bytes, tag at 0, number / handle payloads at 8, `bool` behind the tag (checked below);
// handles are one-pointer refcounted `Gc` / `ByteStr`; tag 0 is `Nil`.
unsafe impl lumen_vm::value::VmValue for Value {
    const BOOL_TAG: u8 = 1;
    const BOOL_OFFSET: usize = if cfg!(target_endian = "little") { 4 } else { 1 };
}

lumen_vm::assert_value_layout!(Value, num: Value::Num(-1.5), bool: Value::Bool(true));

// Both representations place a vector's `z` at byte 4; handles (8-byte aligned on every host, see
// `GcPayload::HandleAlign`) land at the payload offset 8 on 32-bit hosts too.
const _: () = {
    assert!(std::mem::offset_of!(Vec3, x) == 4 && std::mem::offset_of!(Vec3, z) == 0);
    assert!(std::mem::align_of::<Gc<Obj>>() == 8 && std::mem::align_of::<ByteStr>() == 8);
};

/// Luau's type names, by the order `type()` reports them.
pub const TYPE_NAMES: [&str; 13] = [
    "nil", "boolean", "number", "vector", "string", "table", "function", "userdata",
    "userdata", "thread", "buffer", "class", "object",
];

/// The kinds of the values, by tag.
pub const KINDS: [u8; 13] = {
    use lumen_vm::kind::*;
    [
        ON_NIL, ON_BOOL, ON_NUMBER, ON_VALUE, ON_TEXT, ON_MAP, ON_FUNCTION, ON_OPAQUE, ON_OPAQUE, ON_FIBER, ON_BUFFER, ON_CLASS,
        ON_OBJECT,
    ]
};

/// The tags of the values that hold no handle.
const PLAIN: u32 = 1 << 0 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 8;

impl Clone for Value {
    #[inline(always)]
    fn clone(&self) -> Value {
        self.share();
        let mut copy = std::mem::MaybeUninit::uninit();
        // SAFETY: the copy of the bits has the count that `share` gave it.
        unsafe {
            lumen_vm::value::copy_words(self, copy.as_mut_ptr());
            copy.assume_init()
        }
    }
}

impl Value {
    #[inline(always)]
    pub fn tag(&self) -> u8 {
        // SAFETY: the first byte is the discriminant, or its low byte.
        unsafe { *(self as *const Value as *const u8) }
    }

    /// Whether this holds no handle.
    #[inline(always)]
    pub fn is_plain(&self) -> bool {
        PLAIN >> self.tag() & 1 != 0
    }

    /// The count of the references to what this is a handle to.
    ///
    /// # Safety
    /// The value is not [plain](Value::is_plain).
    #[inline(always)]
    unsafe fn count(&self) -> &Cell<u32> {
        const { assert!(GcBox::<Obj>::STRONG_OFFSET == 0 && lumen_vm::string::STRONG_OFFSET == 0) };
        const { assert!(!<Obj as lumen_vm::heap::GcPayload>::LAST_BUT_ONE) };
        &**(self as *const Value as *const u8).add(lumen_vm::value::VALUE_PAYLOAD_OFFSET).cast::<*const Cell<u32>>()
    }

    /// Whether dropping this does no more than [`Value::give_back`].
    #[inline(always)]
    pub fn is_loose(&self) -> bool {
        // SAFETY: only a value with a handle has its count read.
        self.is_plain() || unsafe { self.count() }.get().wrapping_sub(2) < STRONG_STICKY - 2
    }

    /// Give back the count of this [loose](Value::is_loose) value, which is forgotten after.
    #[inline(always)]
    pub fn give_back(&self) {
        if !self.is_plain() {
            // SAFETY: as in `is_loose`.
            let n = unsafe { self.count() };
            n.set(n.get() - 1);
        }
    }

    /// Count this once more, for a copy of its bits.
    #[inline(always)]
    pub fn share(&self) {
        if !self.is_plain() {
            // SAFETY: as in `is_loose`.
            let n = unsafe { self.count() };
            n.set(n.get() + (n.get() != STRONG_STICKY) as u32);
        }
    }

    /// `*self = v`, where the old value is most often one that others hold too.
    #[inline(always)]
    pub fn put(&mut self, v: Value) {
        if self.is_loose() {
            self.give_back();
            // SAFETY: the old value was given back.
            unsafe { std::ptr::write(self, v) };
        } else {
            *self = v;
        }
    }

    /// `type(v)`.
    #[inline]
    pub fn type_name(&self) -> &'static str {
        TYPE_NAMES[self.tag() as usize]
    }

    #[inline]
    pub fn is_nil(&self) -> bool {
        matches!(self, Value::Nil)
    }

    /// Lua truthiness: everything but `nil` and `false`.
    #[inline]
    pub fn truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    #[inline]
    pub fn as_num(&self) -> Option<f64> {
        match self {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }

    /// The heap object behind an object variant.
    #[inline]
    pub fn as_obj(&self) -> Option<&Gc<Obj>> {
        match self {
            Value::Table(g)
            | Value::Function(g)
            | Value::Userdata(g)
            | Value::Thread(g)
            | Value::Buffer(g)
            | Value::Class(g)
            | Value::Object(g) => Some(g),
            _ => None,
        }
    }

    #[inline]
    pub fn as_table(&self) -> Option<&Gc<Obj>> {
        match self {
            Value::Table(g) => Some(g),
            _ => None,
        }
    }

    pub fn str(s: impl AsRef<[u8]>) -> Value {
        Value::Str(ByteStr::from_bytes(s.as_ref()))
    }

    /// Identity of an object or a string buffer, for `%p`-like printing.
    pub fn identity(&self) -> usize {
        match self {
            Value::Str(s) => s.as_ptr() as usize,
            Value::LightUserdata(_, p) => *p,
            v => v.as_obj().map_or(0, |g| Gc::as_ptr(g) as usize),
        }
    }

    /// Raw equality (`rawequal`, table keys): numbers by value (`-0 == 0`), strings by content,
    /// objects by identity.
    pub fn raw_eq(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::Nil, Value::Nil) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Num(a), Value::Num(b)) => a == b,
            (Value::Vector(a), Value::Vector(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::LightUserdata(t1, p1), Value::LightUserdata(t2, p2)) => t1 == t2 && p1 == p2,
            (a, b) => match (a.as_obj(), b.as_obj()) {
                (Some(x), Some(y)) => a.tag() == b.tag() && Gc::ptr_eq(x, y),
                _ => false,
            },
        }
    }

    /// The hash of a table key, consistent with [`Value::raw_eq`].
    pub fn key_hash(&self) -> u64 {
        let raw = match self {
            Value::Nil => 0,
            Value::Bool(b) => 1 + *b as u64,
            Value::Num(n) => norm_zero(*n).to_bits(),
            Value::Vector(v) => {
                let b = |f: f32| (if f == 0.0 { 0.0 } else { f }).to_bits() as u64;
                b(v.x) ^ b(v.y).rotate_left(21) ^ b(v.z).rotate_left(42)
            }
            Value::Str(s) => return str_key_hash(s.cached_hash()),
            Value::LightUserdata(t, p) => (*p as u64) ^ ((*t as u64) << 56),
            v => v.as_obj().map_or(0, |g| Gc::as_ptr(g) as u64),
        };
        mix(raw)
    }
}

/// The key hash of a string whose content hash is `h` (see `StrCore::hash_of`).
#[inline]
pub fn str_key_hash(h: u32) -> u64 {
    mix(h as u64 | 1 << 40)
}

#[inline]
fn norm_zero(n: f64) -> f64 {
    if n == 0.0 {
        0.0
    } else {
        n
    }
}

/// The splitmix64 finalizer: the ordered map probes with the low bits.
#[inline]
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Num(n)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::str(s)
    }
}
impl From<ByteStr> for Value {
    fn from(s: ByteStr) -> Value {
        Value::Str(s)
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Nil => f.write_str("nil"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Num(n) => f.write_str(&crate::number::num_to_string(*n)),
            Value::Vector(v) => write!(f, "vector({}, {}, {})", v.x, v.y, v.z),
            Value::Str(s) => write!(f, "{:?}", s),
            Value::LightUserdata(t, p) => write!(f, "lightuserdata({t}, {p:#x})"),
            v => write!(f, "{}: {:#x}", v.type_name(), v.identity()),
        }
    }
}

// ---- packed array slots ------------------------------------------------------------------------

/// Packed tag of `nil`, which is also the hole of the array part (Luau has no other absence).
pub const T_NIL: u64 = 0x7ff9_0000_0000_0000;
pub const T_BOOL: u64 = 0x7ffa_0000_0000_0000;
pub const T_STR: u64 = 0x7ffb_0000_0000_0000;
pub const T_TABLE: u64 = 0x7ffc_0000_0000_0000;
pub const T_FUNC: u64 = 0x7ffd_0000_0000_0000;
pub const T_UDATA: u64 = 0x7ffe_0000_0000_0000;
pub const T_THREAD: u64 = 0x7fff_0000_0000_0000;
pub const T_BUFFER: u64 = 0xfff9_0000_0000_0000;
/// A value too wide for 48 bits (a vector, a light userdata): a refcounted box of its two
/// `Value` words.
pub const T_BOXED: u64 = 0xfffa_0000_0000_0000;
pub const T_CLASS: u64 = 0xfffb_0000_0000_0000;
pub const T_OBJECT: u64 = 0xfffc_0000_0000_0000;

const _: () = assert!(lumen_vm::value::valid_tags(&[
    T_NIL, T_BOOL, T_STR, T_TABLE, T_FUNC, T_UDATA, T_THREAD, T_BUFFER, T_BOXED, T_CLASS, T_OBJECT
]));

type Boxed = Rc<[u64; 2]>;

/// The NaN-box encoding of [`Value`] for array-part slots. Written by hand rather than with
/// `pack_spec!` because vectors and light userdata do not fit a 48-bit payload and are boxed.
pub enum LuauPack {}

/// An array-part slot.
pub type Slot = Packed<LuauPack>;

const BY_TAG: [u64; 13] = [
    T_NIL, T_BOOL, 0, T_BOXED, T_STR, T_TABLE, T_FUNC, T_UDATA, T_BOXED, T_THREAD, T_BUFFER, T_CLASS,
    T_OBJECT,
];

#[inline]
fn gc_tag(tag: u64) -> Option<u64> {
    Some(match tag {
        T_TABLE => 5,
        T_FUNC => 6,
        T_UDATA => 7,
        T_THREAD => 9,
        T_BUFFER => 10,
        T_CLASS => 11,
        T_OBJECT => 12,
        _ => return None,
    })
}

/// Where a value has a payload of one byte.
const BESIDE: usize = <Value as lumen_vm::value::VmValue>::BOOL_OFFSET;

/// The word of a value that is too large for a slot.
#[cold]
#[inline(never)]
fn boxed(v: &Value) -> u64 {
    lumen_vm::footprint::count(BOX_BYTES);
    let b: Boxed = Rc::new(value_words_of(v));
    // SAFETY: the box moves into the word.
    T_BOXED | unsafe { lumen_vm::value::into_word(b) }
}

#[inline]
fn value_words_of(v: &Value) -> [u64; 2] {
    // Copy only initialized fields. Padding in these two variants
    // cannot be read as a u64. The tag word uses low-byte-first numbering
    // while the payload word has the target's native byte order.
    let mut bytes = [0; 16];
    bytes[0] = v.tag();
    match v {
        Value::Vector(vec) => {
            bytes[4..8].copy_from_slice(&vec.z.to_ne_bytes());
            bytes[8..12].copy_from_slice(&vec.x.to_ne_bytes());
            bytes[12..].copy_from_slice(&vec.y.to_ne_bytes());
        }
        Value::LightUserdata(tag, word) => {
            bytes[BESIDE] = *tag;
            bytes[8..8 + std::mem::size_of::<usize>()].copy_from_slice(&word.to_ne_bytes());
        }
        _ => unreachable!(),
    }
    [u64::from_le_bytes(bytes[..8].try_into().unwrap()), u64::from_ne_bytes(bytes[8..].try_into().unwrap())]
}

// SAFETY: every tag is valid (checked above); handle words own one reference of a `Gc<Obj>`,
// a `ByteStr` or the box `Rc`, released or moved by `drop_handle` / `take_value_words`.
unsafe impl PackSpec for LuauPack {
    type Value = Value;
    const HOLE: u64 = T_NIL;
    const LAYOUT: PackLayoutInfo = PackLayoutInfo {
        word_size: 8,
        payload_mask: PAYLOAD_MASK,
        tag_shift: TAG_SHIFT,
        canon_nan: CANON_NAN,
        hole: T_NIL,
        by_tag: &BY_TAG,
        bool_tag: 1,
        num_tag: 2,
    };

    #[inline(always)]
    fn pack(value: Value) -> u64 {
        // SAFETY: each handle moves into the word.
        unsafe {
            match value {
                Value::Nil => T_NIL,
                Value::Bool(b) => T_BOOL | b as u64,
                Value::Num(n) => num_word(n),
                Value::Str(s) => T_STR | lumen_vm::value::into_word(s),
                Value::Table(g) => T_TABLE | lumen_vm::value::into_word(g),
                Value::Function(g) => T_FUNC | lumen_vm::value::into_word(g),
                Value::Userdata(g) => T_UDATA | lumen_vm::value::into_word(g),
                Value::Thread(g) => T_THREAD | lumen_vm::value::into_word(g),
                Value::Buffer(g) => T_BUFFER | lumen_vm::value::into_word(g),
                Value::Class(g) => T_CLASS | lumen_vm::value::into_word(g),
                Value::Object(g) => T_OBJECT | lumen_vm::value::into_word(g),
                Value::Vector(_) | Value::LightUserdata(..) => boxed(&value),
            }
        }
    }

    #[inline]
    fn is_tag(tag: u64) -> bool {
        matches!(
            tag,
            T_NIL | T_BOOL | T_STR | T_TABLE | T_FUNC | T_UDATA | T_THREAD | T_BUFFER | T_BOXED | T_CLASS
                | T_OBJECT
        )
    }

    #[inline]
    fn is_handle(bits: u64) -> bool {
        matches!(
            bits & !PAYLOAD_MASK,
            T_STR | T_TABLE | T_FUNC | T_UDATA | T_THREAD | T_BUFFER | T_BOXED | T_CLASS | T_OBJECT
        )
    }

    #[inline]
    fn is_native_handle(bits: u64) -> bool {
        bits & !PAYLOAD_MASK != T_BOXED && Self::is_handle(bits)
    }

    #[inline]
    unsafe fn value_words(bits: u64) -> (u64, u64) {
        let tag = bits & !PAYLOAD_MASK;
        match tag {
            T_NIL => (0, 0),
            T_BOOL => (1 | (bits & 1) << (8 * BESIDE), 0),
            T_STR => (4, handle_payload(bits & PAYLOAD_MASK)),
            T_BOXED => {
                // SAFETY: the word holds a live box.
                let b = ManuallyDrop::new(unsafe { lumen_vm::value::read_word::<Boxed>(bits) });
                (b[0], b[1])
            }
            _ => match gc_tag(tag) {
                Some(t) => (t, handle_payload(bits & PAYLOAD_MASK)),
                None => (2, bits),
            },
        }
    }

    #[inline]
    unsafe fn take_value_words(bits: u64) -> (u64, u64) {
        let words = unsafe { Self::value_words(bits) };
        if bits & !PAYLOAD_MASK == T_BOXED {
            // These variants contain no handles after unpacking.
            lumen_vm::value::drop_word::<Boxed>(bits);
        }
        words
    }

    #[inline]
    unsafe fn clone_value_words(bits: u64) -> (u64, u64) {
        let tag = bits & !PAYLOAD_MASK;
        match tag {
            T_NIL => (0, 0),
            T_BOOL => (1 | (bits & 1) << (8 * BESIDE), 0),
            T_STR => (4, handle_payload(lumen_vm::value::clone_bits::<ByteStr>(bits))),
            T_BOXED => {
                let b = ManuallyDrop::new(lumen_vm::value::read_word::<Boxed>(bits));
                (b[0], b[1])
            }
            _ => match gc_tag(tag) {
                Some(t) => (t, handle_payload(lumen_vm::value::clone_bits::<Gc<Obj>>(bits))),
                None => (2, bits),
            },
        }
    }

    #[inline]
    unsafe fn clone_handle(bits: u64) {
        match bits & !PAYLOAD_MASK {
            T_STR => std::mem::forget(lumen_vm::value::clone_word::<ByteStr>(bits)),
            T_BOXED => std::mem::forget(lumen_vm::value::clone_word::<Boxed>(bits)),
            t if gc_tag(t).is_some() => {
                std::mem::forget(lumen_vm::value::clone_word::<Gc<Obj>>(bits))
            }
            _ => {}
        }
    }

    #[inline]
    unsafe fn drop_handle(bits: u64) {
        match bits & !PAYLOAD_MASK {
            T_STR => lumen_vm::value::drop_word::<ByteStr>(bits),
            T_BOXED => lumen_vm::value::drop_word::<Boxed>(bits),
            t if gc_tag(t).is_some() => lumen_vm::value::drop_word::<Gc<Obj>>(bits),
            _ => {}
        }
    }
}

/// The bytes of the box of a value that is too large for a slot.
pub(crate) const BOX_BYTES: usize = lumen_vm::footprint::block(size_of::<[usize; 2]>() + size_of::<[u64; 2]>());

#[inline]
pub(crate) fn is_table(s: &Slot) -> bool {
    s.tag() == T_TABLE
}

/// Whether a packed slot has such a box.
#[inline]
pub(crate) fn is_boxed(s: &Slot) -> bool {
    s.tag() == T_BOXED
}

/// The string a packed slot holds, borrowed (no refcount traffic).
#[inline]
pub(crate) fn slot_str(s: &Slot) -> Option<ManuallyDrop<ByteStr>> {
    // SAFETY: the tag's payload is a live `ByteStr` owned by the slot.
    (s.tag() == T_STR).then(|| ManuallyDrop::new(unsafe { lumen_vm::value::read_word::<ByteStr>(s.bits()) }))
}

/// The object a packed slot holds, borrowed (no refcount traffic).
#[inline]
pub fn slot_obj(s: &Slot) -> Option<ManuallyDrop<Gc<Obj>>> {
    let tag = s.tag();
    // SAFETY: an object tag's payload is a live `Gc<Obj>` owned by the slot.
    gc_tag(tag).map(|_| unsafe { lumen_vm::value::read_word::<Gc<Obj>>(s.bits()) }).map(ManuallyDrop::new)
}

#[test]
fn boxed_slots_release_only_when_consumed() {
    for v in [Value::Vector(Vec3::new(1.0, -2.0, 3.5)), Value::LightUserdata(37, usize::MAX)] {
        let slot = Slot::pack(v.clone());
        // SAFETY: both variants are held by an auxiliary Rc under T_BOXED.
        let weak = {
            let boxed = unsafe { slot.handle::<Boxed>(T_BOXED) }.unwrap();
            Rc::downgrade(&boxed)
        };
        assert!(slot.get().raw_eq(&v));
        assert!(slot.unpack().raw_eq(&v));
        assert_eq!(weak.strong_count(), 1);
        assert!(slot.into_value().raw_eq(&v));
        assert_eq!(weak.strong_count(), 0);
    }
}
