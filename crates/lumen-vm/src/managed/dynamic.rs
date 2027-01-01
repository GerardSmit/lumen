//! Runtime of the dynamic tier. See [`crate::aot_abi::dynamic`] for the
//! contract with compiled code.
//!
//! Ownership has one rule. A [`Value`] owns its reference, wherever it is
//! stored: a register, a table, a cell, an upvalue, the result pack or a Rust
//! local. Cloning acquires and dropping releases. Values inside payloads are
//! traced, and every other value is an external root for the collector.
//!
//! # Safety
//! Services run on the context's owner thread with `base` pointing into the
//! current activation. No payload may stay borrowed across an allocation, a
//! drop of a foreign value, or a call into compiled code. Clone what is needed
//! out of a borrow first.
use super::*;
use crate::aot_abi::dynamic as abi;
pub use abi::{Hook, Intrinsic, Rules, Word};
use alloc::vec::Vec;

mod arith;
#[cfg(feature = "aot-bigint")]
mod big;
#[cfg(feature = "aot-bind")]
pub mod bind;
#[cfg(feature = "aot-buffer")]
mod bytes;
mod call;
#[cfg(test)]
mod collection;
#[cfg(feature = "aot-fiber")]
mod fiber;
mod image;
mod library;
mod number;
mod parts;
mod table;
mod text;
#[cfg(feature = "aot-buffer")]
mod typed;
#[cfg(feature = "aot-buffer")]
mod memory;

pub use arith::*;
pub use call::*;
#[cfg(feature = "aot-fiber")]
pub use fiber::*;
pub use image::*;
pub use library::*;
pub use table::*;
pub use text::*;

pub type ServiceFn = unsafe extern "C" fn(*mut Context, *mut Word, u32, u32, u32, u32) -> u32;
/// A compiled function. `pc` is 0, or the continuation after a suspension.
pub type Body = unsafe extern "C" fn(*mut Context, *mut Word, u32) -> u32;
/// Receives complete fragments. Channel 0 is ordinary output, 1 is errors.
pub type Output = unsafe extern "C" fn(u32, *const u8, u32);
/// Reads a clock of the host in seconds: source 0 is monotonic, 1 is the wall clock.
pub type Clock = unsafe extern "C" fn(u32) -> f64;
/// The error is a status. Its kind or thrown value is pending in the context.
pub type Res<T> = Result<T, u32>;

/// An owned word.
#[repr(transparent)]
#[derive(Debug)]
pub struct Value(Word);

/// The text of a TEXT word, without counting another owner: it never drops the buffer.
///
/// # Safety
/// Something owns the word's text for as long as the view is used.
pub(super) unsafe fn text_view(word: Word) -> core::mem::ManuallyDrop<Text> {
    core::mem::ManuallyDrop::new(Text {
        mode: word.aux & abi::TEXT_MODE,
        buffer: crate::string::StrCore::from_raw(word.bits as usize as *const u8),
        symbol: word.aux & abi::TEXT_SYMBOL != 0,
    })
}

/// The bytes of a text held in its word (see [`abi::SHORT`]).
#[derive(Clone, Copy)]
pub(super) struct Short([u8; 8]);

impl Short {
    pub(super) fn of(word: Word) -> Option<Self> { (word.tag == abi::SHORT).then(|| Self(word.bits.to_le_bytes())) }
    pub(super) fn mode(&self) -> u32 { u32::from(self.0[7] >> 4) }
    pub(super) fn bytes(&self) -> &[u8] { &self.0[..usize::from(self.0[7] & 15)] }
    pub(super) fn ascii(&self) -> bool { u64::from_le_bytes(self.0) & 0x0080_8080_8080_8080 == 0 }
    /// The text with its ASCII letters in the other case.
    pub(super) fn cased(&self, lower: bool) -> Value {
        const TEXT: u64 = u64::MAX >> 8;
        let bits = u64::from_le_bytes(self.0);
        let text = if lower { lumen_common::scan::lower(bits & TEXT) } else { lumen_common::scan::upper(bits & TEXT) };
        Value(Word { tag: abi::SHORT, aux: self.mode() & abi::TEXT_MODE, bits: text | bits & !TEXT })
    }
    /// The text, unless it is of bytes that are none.
    pub(super) fn str(&self) -> Option<&str> {
        if self.ascii() {
            // SAFETY: all of it is ASCII.
            return Some(unsafe { core::str::from_utf8_unchecked(self.bytes()) });
        }
        core::str::from_utf8(self.bytes()).ok()
    }
}

#[inline(always)]
fn change<T>(t: &mut Table, f: impl FnOnce(&mut Table) -> Option<T>) -> Option<T> {
    let out = f(t);
    if t.stale() { t.expose(); }
    if t.placed { t.check_places(); }
    debug_assert!(t.view_holds(), "compiled code takes the object to have fields alone");
    out
}

impl Payload {
    /// Run `f` on the table that this has, and none that is made for it.
    #[inline(always)]
    fn change_made<T>(&mut self, f: impl FnOnce(&mut Table) -> Option<T>) -> Option<T> {
        let Payload { shape, kind: Kind::Dynamic(Object::Table(t)), .. } = self else { return None };
        let out = change(&mut **t, f);
        *shape = t.publish();
        out
    }
}

impl Value {
    pub const NIL: Self = Self(Word::NIL);
    pub const HOLE: Self = Self(Word { tag: abi::HOLE, aux: 0, bits: 0 });
    pub const NULL: Self = Self(Word { tag: abi::NULL, aux: 0, bits: 0 });
    pub const fn num(n: f64) -> Self { Self(Word::num(n)) }
    pub const fn int(n: i64) -> Self { Self(Word::int(n)) }
    pub const fn bool(b: bool) -> Self { Self(Word::bool(b)) }
    pub const fn plain(word: Word) -> Self { assert!(!abi::counted(word.tag)); Self(word) }
    fn native_method(id: u32) -> Self {
        let native = Word::native(id);
        Self::plain(Word { bits: native.bits | abi::NATIVE_METHOD, ..native })
    }
    /// [`Self::native_method`] as what values of the kind `kind` have under a name, read without calling it.
    fn method_of(kind: u8, id: u32) -> Self {
        let mut method = Self::native_method(id);
        if kind == abi::ON_LIST { method.0.bits |= abi::LIST_METHOD; }
        method
    }
    pub fn object(root: Gc<Payload>) -> Self {
        Self(Word { tag: abi::REF, aux: 0, bits: Gc::into_raw(root) as usize as u64 })
    }
    /// A text value, owning the text's buffer.
    pub(super) fn text(text: Text) -> Self {
        if !text.symbol && text.buffer.len() <= abi::SHORT_BYTES {
            if let Some(v) = Self::short(text.mode, text.buffer.as_bytes()) { return v; }
        }
        let aux = text.mode | if text.symbol { abi::TEXT_SYMBOL } else { 0 };
        Self(Word { tag: abi::TEXT, aux, bits: text.buffer.into_raw() as usize as u64 })
    }
    /// The text of `bytes` in unit mode `mode` held in its word, when it is that short.
    pub(super) fn short(mode: u32, bytes: &[u8]) -> Option<Self> {
        Word::short(mode, bytes).map(Self)
    }
    /// Run `f` on the text of a TEXT word, without counting another owner. A text held in its word
    /// gets a buffer of its own for `f`.
    pub(super) fn with_text<T>(&self, f: impl FnOnce(&Text) -> T) -> Option<T> {
        if let Some(s) = Short::of(self.0) {
            let text = Text { mode: s.mode(), buffer: crate::string::StrCore::try_from_bytes(s.bytes())?, symbol: false };
            return Some(f(&text));
        }
        if self.0.tag != abi::TEXT { return None; }
        // SAFETY: this value owns the buffer while `f` runs.
        let text = unsafe { text_view(self.0) };
        Some(f(&text))
    }
    /// Whether this is the text `name`, and no symbol.
    pub(super) fn spells(&self, name: &[u8]) -> bool {
        match Short::of(self.word()) {
            Some(short) => short.bytes() == name,
            None => self.tag() == abi::TEXT && self.with_text(|t| !t.symbol && t.buffer.try_flatten() && t.bytes() == name) == Some(true),
        }
    }
    /// Mark a text constant with its index, which every copy of the value keeps.
    pub(super) fn name_constant(&mut self, index: usize) { self.0.name_constant(index); }
    pub const fn word(&self) -> Word { self.0 }
    pub const fn tag(&self) -> u32 { self.0.tag }
    pub const fn is_nil(&self) -> bool { self.0.tag == abi::NIL }
    /// NIL, NULL or HOLE.
    pub const fn is_empty(&self) -> bool { self.0.tag <= abi::HOLE }
    /// The payload of a reference.
    pub fn handle(&self) -> Option<Handle> {
        (self.0.tag == abi::REF).then_some(self.0.bits as usize as Handle)
    }
    /// Drop this, with `later` for a reference.
    #[inline(always)]
    fn let_go(self, later: &mut impl FnMut(Gc<Payload>)) {
        match self.handle() {
            // SAFETY: the count is the one this has.
            Some(h) => { core::mem::forget(self); later(unsafe { Gc::from_raw(h) }) }
            None => drop(self),
        }
    }
    /// The payload of a reference, borrowed for as long as this value.
    pub fn payload(&self) -> Option<&GcBox<Payload>> {
        // SAFETY: an owned reference keeps its box alive.
        self.handle().map(|h| unsafe { &*h })
    }
    pub fn same(&self, other: &Self) -> bool {
        (self.0.tag == other.0.tag) & (self.0.bits == other.0.bits)
    }
    pub fn as_bool(&self) -> Option<bool> {
        (self.0.tag == abi::BOOL).then_some(self.0.bits != 0)
    }
    /// The exact integer of INT, INT32 or BOOL-free integral doubles.
    pub fn as_index(&self) -> Option<i64> {
        match self.0.tag {
            abi::INT | abi::INT32 => Some(self.0.bits as i64),
            abi::NUM => {
                let n = f64::from_bits(self.0.bits);
                let i = n as i64;
                (i as f64 == n && n.abs() < abi::EXACT as f64).then_some(i)
            }
            _ => None,
        }
    }
    /// The double of NUM, FLOAT32, INT or INT32.
    pub fn as_num(&self) -> Option<f64> {
        match self.0.tag {
            abi::NUM => Some(f64::from_bits(self.0.bits)),
            abi::FLOAT32 => Some(f32::from_bits(self.0.bits as u32) as f64),
            abi::INT | abi::INT32 => Some(self.0.bits as i64 as f64),
            _ => None,
        }
    }
    /// Run `f` on this value's table.
    pub fn with_table<T>(&self, f: impl FnOnce(&mut Table) -> T) -> Option<T> {
        self.change_table(|t| {
            let out = f(t);
            t.expose();
            t.note_write();
            Some(out)
        })
    }
    /// [`Value::with_table`] for an `f` that changes no more than the entry whose key has the hash `name`, when that
    /// is known.
    pub(super) fn with_entry<T>(&self, name: impl FnOnce() -> Option<u64>, f: impl FnOnce(&mut Table) -> T) -> Option<T> {
        self.change_table(|t| {
            let out = f(t);
            t.expose();
            t.note_entry(name);
            Some(out)
        })
    }
    /// Run `f`, which refreshes the view where it has to, on this value's table. Every change to a table goes
    /// through here, so that the shape compiled code finds without the view stays that of the view.
    #[inline]
    fn change_table<T>(&self, f: impl FnOnce(&mut Table) -> Option<T>) -> Option<T> {
        let mut payload = self.payload()?.borrow_mut();
        if let Kind::Dynamic(Object::Table(_)) = payload.kind { return payload.change_made(f); }
        // SAFETY: the payload is borrowed until the end.
        change(&mut unsafe { table::Opened::of(&mut *payload) }?.table, f)
    }
    /// [`Value::edit_table`] for one that is sure to have a table when it is what the caller looks for, such as a map.
    #[inline(always)]
    pub(super) fn edit_made_table<T>(&self, f: impl FnOnce(&mut Table) -> Option<T>) -> Option<T> {
        self.payload()?.borrow_mut().change_made(f)
    }
    /// Replace one plain value of this table as [`Table::replace_plain_at`] does.
    /// Compiled code sees the same of the table after, and every key finds the entry it found, so
    /// unlike [`Value::with_table`] no count of changes moves.
    pub(super) fn replace_plain_at(&self, pos: usize, key: &Value, value: Value) -> Result<Value, Value> {
        let Some(payload) = self.payload() else { return Err(value) };
        let payload = &mut *payload.borrow_mut();
        match &mut payload.kind {
            Kind::Dynamic(Object::Table(t)) => t.replace_plain_at(pos, key, value),
            // SAFETY: the object is there, and only a field changes.
            Kind::Dynamic(Object::Bare(b)) => unsafe { b.table(payload.shape) }.replace_plain_at(pos, key, value),
            _ => Err(value),
        }
    }
    /// Run `f` on this value's table. Unlike [`Value::with_table`], `f` itself refreshes what compiled
    /// code sees where it changes that, and counts a change that a lookup can see.
    pub(super) fn edit_table<T>(&self, f: impl FnOnce(&mut Table) -> T) -> Option<T> { self.change_table(|t| Some(f(t))) }
    /// Run `f` on this value's table, which added fields to the shape the table grows when it
    /// answers: one, whose name has the hash `name`, or any without that. Only then is what
    /// compiled code sees of its fields refreshed.
    pub(super) fn add_to_table<T>(&self, name: Option<u64>, f: impl FnOnce(&mut Table) -> Option<T>) -> Option<T> {
        self.change_table(|t| {
            let out = f(t)?;
            t.expose_fields();
            t.note_entry(|| name);
            Some(out)
        })
    }
    /// The kind and whether nothing changes, of a list or tuple that has no table because it is no more than elements.
    #[inline]
    fn plain_kind(&self) -> Option<(u32, bool)> {
        let payload = self.payload()?.borrow();
        let Kind::Dynamic(Object::List(_)) = &payload.kind else { return None };
        Some((abi::library_kind(payload.shape), abi::library_frozen(payload.shape)))
    }
    /// Run `f` on the elements of such a list or tuple.
    #[inline]
    fn change_plain<T>(&self, f: impl FnOnce(&mut table::Items) -> T) -> Option<T> {
        let payload = &mut *self.payload()?.borrow_mut();
        let Kind::Dynamic(Object::List(items)) = &mut payload.kind else { return None };
        let out = f(items);
        table::plain::changed(payload);
        Some(out)
    }
    /// Have such a list, which takes stores and owns its elements, make room for one more.
    fn grow_plain(&self) -> bool {
        let Some(payload) = self.payload() else { return false };
        let payload = &mut *payload.borrow_mut();
        let Kind::Dynamic(Object::List(items)) = &mut payload.kind else { return false };
        payload.shape == abi::PLAIN_LIST && items.len() < u32::MAX as usize / 4 && items.try_reserve(1).is_ok()
    }
    /// The kind of this value's table, and whether it is frozen.
    #[inline]
    pub(super) fn kind_and_lock(&self) -> Option<(u32, bool)> {
        self.plain_kind().or_else(|| self.read_table(|t| (t.kind, t.frozen())))
    }
    /// Look at the elements of this value's table when `takes` accepts its kind.
    #[inline]
    pub(super) fn read_elements<T>(&self, takes: impl FnOnce(u32) -> bool, f: impl FnOnce(&[Value]) -> T) -> Option<T> {
        self.read_stored(|kind, items| takes(kind).then(|| f(items))).flatten()
    }
    /// Look at the kind of this value's table and at its elements as they are stored.
    #[inline]
    pub(super) fn read_stored<T>(&self, f: impl FnOnce(u32, &table::Items) -> T) -> Option<T> {
        self.read_stored_table(|kind, items, _| f(kind, items))
    }

    /// Also expose the table, when present, for checking indexing hooks.
    #[inline]
    fn read_stored_table<T>(&self, f: impl FnOnce(u32, &table::Items, Option<&Table>) -> T) -> Option<T> {
        let payload = self.payload()?.borrow();
        match &payload.kind {
            Kind::Dynamic(Object::List(items)) => Some(f(abi::library_kind(payload.shape), items, None)),
            Kind::Dynamic(Object::Table(t)) => Some(f(t.kind, &t.items, Some(t))),
            Kind::Dynamic(Object::Bare(_)) => Some(f(abi::OBJECT, &table::Items::new(), None)),
            _ => None,
        }
    }
    /// Run `f` on the elements of this value's table when `takes` accepts its kind and whether it is frozen. Unlike
    /// [`Value::with_table`], only what compiled code sees of the elements is refreshed after.
    pub(super) fn with_elements<T>(&self, takes: impl FnOnce(u32, bool) -> bool, f: impl FnOnce(&mut Vec<Value>) -> T) -> Option<T> {
        if let Some((kind, frozen)) = self.plain_kind() {
            return if takes(kind, frozen) { self.change_plain(|items| items.vec(f)) } else { None };
        }
        self.change_table(|t| {
            if !takes(t.kind, t.frozen()) { return None; }
            let out = t.items.vec(f);
            t.expose_items();
            t.note_write();
            Some(out)
        })
    }
    /// Take the element at `at` out of a mutable list. None, with nothing done, for others and when there is none.
    pub(super) fn take_item(&self, at: usize) -> Option<Value> {
        let take = |items: &mut table::Items| (at < items.len()).then(|| items.remove(at));
        if let Some(plain) = self.plain_kind() { return if plain == (abi::LIST, false) { self.change_plain(take).flatten() } else { None }; }
        self.change_table(|t| {
            if t.kind != abi::LIST || t.frozen() { return None; }
            let out = take(&mut t.items)?;
            t.expose_items();
            t.note_write();
            Some(out)
        })
    }
    /// Run `f` on the elements of a mutable list that borrows them. None, with nothing done, for others and when `f`
    /// answers so.
    pub(super) fn with_borrowed<T>(&self, f: impl FnOnce(&mut table::Items) -> Option<T>) -> Option<T> {
        if let Some(plain) = self.plain_kind() {
            if plain != (abi::LIST, false) { return None; }
            return self.change_plain(|items| if items.borrows() { f(items) } else { None }).flatten();
        }
        self.change_table(|t| {
            if t.kind != abi::LIST || t.frozen() || !t.items.borrows() { return None; }
            let out = f(&mut t.items)?;
            t.expose_items();
            t.note_write();
            Some(out)
        })
    }
    /// Let `f` change the order of the elements of a mutable list where they are. None, with nothing done, for others.
    pub(super) fn permute<T>(&self, f: impl FnOnce(&mut [Value]) -> T) -> Option<T> {
        if let Some(plain) = self.plain_kind() {
            return if plain == (abi::LIST, false) { self.change_plain(|items| f(items.order())) } else { None };
        }
        self.change_table(|t| {
            if t.kind != abi::LIST || t.frozen() { return None; }
            let out = f(t.items.order());
            t.note_write();
            Some(out)
        })
    }
    /// Read this value's table. Unlike [`Value::with_table`] it leaves the table's view as it is,
    /// which only a change needs to refresh.
    pub fn read_table<T>(&self, f: impl FnOnce(&Table) -> T) -> Option<T> {
        let payload = self.payload()?.borrow();
        let made;
        let t: &Table = match &payload.kind {
            Kind::Dynamic(Object::Table(t)) => t,
            // SAFETY: the payload stays borrowed as long as the table.
            Kind::Dynamic(Object::Bare(b)) => { made = unsafe { b.table(payload.shape) }; &made }
            // SAFETY: as above.
            Kind::Dynamic(Object::List(items)) => { made = unsafe { table::plain::table(payload.shape, items) }; &made }
            _ => return None,
        };
        Some(f(t))
    }
    /// Change this value's table in a way no lookup sees, such as what it caches about itself:
    /// unlike [`Value::with_table`], what was cached about its answers stays.
    pub(super) fn adjust_table<T>(&self, f: impl FnOnce(&mut Table) -> T) -> Option<T> {
        self.change_table(|t| {
            let out = f(t);
            t.expose();
            // What the global records allow compiled code depends on the flags of the scope.
            if t.scope { table::wrote(); }
            Some(out)
        })
    }
    pub fn with_function<T>(&self, f: impl FnOnce(&Function) -> T) -> Option<T> {
        match &self.payload()?.borrow().kind {
            Kind::Dynamic(Object::Function(t)) => Some(f(t)),
            _ => None,
        }
    }
    fn change_function<T>(&self, f: impl FnOnce(&mut Function) -> T) -> Option<T> {
        match &mut self.payload()?.borrow_mut().kind {
            Kind::Dynamic(Object::Function(t)) => {
                let marker = t.captures.length;
                let out = f(t);
                t.expose();
                // Compiled code remembers what it knows a function by for as long as no change is counted.
                if marker != 0 && marker != t.captures.length { table::changed(); }
                Some(out)
            }
            _ => None,
        }
    }
    /// Table kind, or None for every other value.
    pub fn table_kind(&self) -> Option<u32> {
        let payload = self.payload()?.borrow();
        match &payload.kind {
            Kind::Dynamic(Object::Table(t)) => Some(t.kind),
            Kind::Dynamic(Object::Bare(_)) => Some(abi::OBJECT),
            Kind::Dynamic(Object::List(_)) => Some(abi::library_kind(payload.shape)),
            _ => None,
        }
    }
    /// Whether it is an object or a class.
    #[inline]
    pub(crate) fn is_object(&self) -> bool {
        self.payload().is_some_and(|p| match &p.borrow().kind {
            Kind::Dynamic(Object::Table(t)) => matches!(t.kind, abi::OBJECT | abi::CLASS),
            Kind::Dynamic(Object::Bare(_)) => true,
            _ => false,
        })
    }
    pub fn is_text(&self) -> bool {
        matches!(self.0.tag, abi::TEXT | abi::SHORT) || self.payload().is_some_and(|p| matches!(p.borrow().kind, Kind::Text(_)))
    }
}

impl Value {
    /// The count of owners of what this value has a count of, see [`abi::STRONG_OFFSET`].
    #[inline(always)]
    fn owners(&self) -> Option<&core::cell::Cell<u32>> {
        // SAFETY: what an owned count is of is alive.
        abi::counted(self.0.tag).then(|| unsafe { &*(self.0.bits as usize as *const u8).add(abi::STRONG_OFFSET as usize).cast() })
    }

    /// Count one more owner, for a copy of the bits.
    #[inline(always)]
    fn share(&self) {
        if let Some(n) = self.owners() { n.set(n.get() + u32::from(n.get() != abi::STRONG_STICKY)); }
    }

    /// Give up the count of `word`, which is the last one or never changes.
    ///
    /// # Safety
    /// The word owns that count, and is not used after.
    #[cold]
    #[inline(never)]
    unsafe fn give_up(word: Word) {
        let at = word.bits as usize;
        if word.tag == abi::REF { Gc::decrement_strong_count(at as Handle) } else { drop(crate::string::StrCore::from_raw(at as *const u8)) }
    }
}

impl Clone for Value {
    #[inline]
    fn clone(&self) -> Self {
        self.share();
        Self(self.0)
    }
}

impl Drop for Value {
    #[inline]
    fn drop(&mut self) {
        let Some(n) = self.owners() else { return };
        if n.get().wrapping_sub(2) < abi::STRONG_STICKY - 2 { return n.set(n.get() - 1); }
        // SAFETY: gives up exactly the count this value owns.
        unsafe { Self::give_up(self.0) }
    }
}

impl Default for Value {
    fn default() -> Self { Self::NIL }
}

const _: () = assert!(
    crate::heap::GcBox::<crate::managed::Payload>::STRONG_OFFSET == abi::STRONG_OFFSET as usize
        && crate::heap::STRONG_STICKY == abi::STRONG_STICKY
        && !<crate::managed::Payload as crate::heap::GcPayload>::LAST_BUT_ONE
        && crate::string::STRONG_OFFSET == abi::STRONG_OFFSET as usize
        && crate::string::STRONG_STICKY == abi::STRONG_STICKY
);

static EMPTY: abi::Direct = abi::Direct {
    data: 0, readable: 0, writable: 0, count: 0, room: 0, fields: 0, stores: 0,
    own_native: 0,
    shape: 0, slots: 0, writes: 0, proto: 0, length: 0, grown: 0, field_room: 0,
};

/// The function a method call site found on receivers of one shape and prototype, or on one
/// class, while no table that lookup went through changed. Compiled code reads it as an
/// [`abi::Method`].
#[derive(Default)]
#[repr(C)]
pub(in crate::managed::dynamic) struct MethodSite {
    /// The shape of the receivers, or zero for the one receiver `proto`.
    pub shape: u64,
    /// The prototype as [`abi::Direct::proto`] names it, or zero for a class.
    pub key: u64,
    pub function: Value,
    pub changes: u32,
    /// Whether the receiver is passed to the function: 1 or 0.
    pub passes: u32,
    /// The prototype of those receivers, or that one receiver.
    pub proto: Value,
    /// For a field read, one more than the slot those receivers hold the field in; else zero.
    pub slot: u32,
    /// One version of one receiver's own native fields. Holds no owner.
    own_native: u32,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<MethodSite>() == size_of::<abi::Method>());
    assert!(offset_of!(MethodSite, shape) == offset_of!(abi::Method, shape));
    assert!(offset_of!(MethodSite, key) == offset_of!(abi::Method, proto));
    assert!(offset_of!(MethodSite, function) == offset_of!(abi::Method, function));
    assert!(offset_of!(MethodSite, changes) == offset_of!(abi::Method, changes));
    assert!(offset_of!(MethodSite, passes) == offset_of!(abi::Method, passes));
    assert!(offset_of!(MethodSite, proto) == offset_of!(abi::Method, owner));
    assert!(offset_of!(MethodSite, slot) == offset_of!(abi::Method, slot));
    assert!(offset_of!(MethodSite, own_native) == offset_of!(abi::Method, spare));
};

/// What reading a field of a shape gives. Compiled code reads it as an [`abi::Lookup`].
#[derive(Default)]
#[repr(C)]
pub(in crate::managed::dynamic) struct LookupSite {
    pub shape: u64,
    pub key: u64,
    pub proto: u64,
    pub changes: u32,
    pub kind: u32,
    pub value: Value,
    pub owner: Value,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<LookupSite>() == size_of::<abi::Lookup>() && size_of::<LookupSite>() == 64);
    assert!(offset_of!(LookupSite, shape) == offset_of!(abi::Lookup, shape));
    assert!(offset_of!(LookupSite, key) == offset_of!(abi::Lookup, key));
    assert!(offset_of!(LookupSite, proto) == offset_of!(abi::Lookup, proto));
    assert!(offset_of!(LookupSite, changes) == offset_of!(abi::Lookup, changes));
    assert!(offset_of!(LookupSite, kind) == offset_of!(abi::Lookup, kind));
    assert!(offset_of!(LookupSite, value) == offset_of!(abi::Lookup, value));
    assert!(offset_of!(LookupSite, owner) == offset_of!(abi::Lookup, owner));
};

/// What constructing an instance of `class` found: the prototype of its instances and the function
/// that initializes them, or NIL, with what entering that function directly takes. Kept while no
/// table it read changed.
pub(in crate::managed::dynamic) struct Made {
    pub class: Value,
    pub changes: u32,
    pub proto: Value,
    pub init: Value,
    pub plan: Option<Plan>,
    /// How many fields the instances had room for when one last needed more, for the next ones to
    /// be born with.
    pub room: Cell<u32>,
}

/// What entering an initializer directly takes: its body, function index, registers with the
/// scratch ones, parameters, and whether it reads the class it constructs.
#[derive(Clone, Copy)]
pub(in crate::managed::dynamic) struct Plan {
    pub body: Body,
    pub index: u32,
    pub size: usize,
    pub params: usize,
    /// How many arguments it takes at least, the object included. The parameters left stay NIL.
    pub least: usize,
    /// It takes the object it initializes first.
    pub receives: bool,
    pub reads_target: bool,
    /// It keeps the arguments that are left over.
    pub extras: bool,
}

/// The classes whose constructions are kept at once.
pub(in crate::managed::dynamic) const MADE: usize = 32;

/// Where the value of a global is while the globals did not change, by the constant that names it.
/// Compiled code reads it as an [`abi::Global`].
#[repr(C)]
pub(in crate::managed::dynamic) struct GlobalSite {
    pub cell: u64,
    pub writes: u32,
    pub replaces: u32,
}

impl Default for GlobalSite {
    fn default() -> Self { Self { cell: 0, writes: u32::MAX, replaces: 0 } }
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<GlobalSite>() == size_of::<abi::Global>());
    assert!(offset_of!(GlobalSite, cell) == offset_of!(abi::Global, cell));
    assert!(offset_of!(GlobalSite, writes) == offset_of!(abi::Global, writes));
    assert!(offset_of!(GlobalSite, replaces) == offset_of!(abi::Global, replaces));
};

/// How a call enters a closure directly: its body, the registers of its activation and where the
/// `given` arguments from `first` go: `params` to parameters, the rest of `bound` to `extra` varargs.
#[derive(Clone, Copy)]
pub(in crate::managed::dynamic) struct Entry {
    pub body: Body,
    pub info: u32,
    /// Registers of an activation, scratch included.
    pub size: usize,
    pub params: usize,
    pub given: usize,
    pub bound: usize,
    pub extra: usize,
    pub first: u32,
    /// Whether the receiver below the callee is passed first.
    pub passes: bool,
}

/// The place of the arguments of a direct call, whose slots hold NIL.
pub(in crate::managed::dynamic) struct Frame<'c> {
    ctx: &'c Context,
    /// Where the registers start, and where the extra arguments below them do.
    base: usize,
    start: usize,
    params: usize,
    bound: usize,
    next: usize,
}

impl Frame<'_> {
    /// The next argument. Those that the function does not bind go.
    #[inline]
    pub fn push(&mut self, v: Value) {
        if self.next == self.bound { return; }
        let slot = if self.next < self.params { self.base + self.next } else { self.start + (self.next - self.params) };
        self.next += 1;
        // SAFETY: inside the range that who made this reserved on the stack.
        drop(unsafe { core::mem::replace(&mut *self.ctx.slot(slot), v) });
    }
}

impl Entry {
    /// Fixed frame copies cannot skip extra arguments or build a vararg
    /// area. A scalar caller has already checked its own argument layout
    /// and can still use the retained closure as an identity witness.
    fn site(self, bits: u64) -> abi::Site {
        const _: () = assert!(core::mem::align_of::<GcBox<Payload>>() >= 2);
        let direct = self.extra == 0 && self.bound == self.given;
        let function = if direct { bits } else { bits | abi::Site::IDENTITY_ONLY };
        abi::Site {
            function, info: self.info, passes: u32::from(self.passes), spare: 0,
            body: self.body as usize as u64, size: self.size as u32,
        }
    }

    /// The register of argument `i`.
    pub fn source(&self, i: usize) -> u32 {
        if self.passes && i > 0 { self.first + 1 + i as u32 } else { self.first + i as u32 }
    }
}

/// What a call site of compiled code called last: a closure it enters directly while it calls
/// that closure again.
#[derive(Default)]
pub(in crate::managed::dynamic) struct CallSite {
    /// The closure, kept so that its address names it.
    pub function: Value,
    pub entry: Option<Entry>,
    /// How often the site learned a callee. One that keeps changing is left to the general call.
    pub learned: u32,
    /// Last checked table epoch for a retained native conversion object.
    pub conversion_epoch: u32,
}

/// The view of an object without elements.
pub(super) fn no_view() -> u64 { core::ptr::from_ref(&EMPTY) as usize as u64 }

const _: () = assert!(GcBox::<Payload>::VALUE_OFFSET + core::mem::offset_of!(Payload, view) == abi::VIEW_OFFSET as usize);
const _: () = assert!(GcBox::<Payload>::VALUE_OFFSET + core::mem::offset_of!(Payload, shape) == abi::RECORD_SHAPE as usize);
const _: () = assert!(GcBox::<Payload>::VALUE_OFFSET + core::mem::offset_of!(Payload, scratch) == abi::SCRATCH_OFFSET as usize);
// An object is all that its kind is, and starts with the tag, then.
const _: () = assert!(size_of::<Kind>() == size_of::<Object>());
const _: () = assert!(GcBox::<Payload>::VALUE_OFFSET + core::mem::offset_of!(Payload, kind) + 8 == abi::RECORD_PROTO as usize);
const _: () = assert!(GcBox::<Payload>::VALUE_OFFSET + core::mem::offset_of!(Payload, kind) == abi::RECORD_KIND as usize);

/// Payloads of this tier. Text reuses the existing text kind. The representation puts [`Seen`] where compiled code
/// looks for it, right behind a tag that also stands for the other kinds of payloads.
#[repr(u32)]
pub(super) enum Object {
    Table(TableBox) = abi::KIND_TABLE,
    /// An object that needs no table.
    Bare(Bare),
    /// The elements of a list or tuple that needs none.
    List(table::Items),
    Function(table::InSlot<Function>),
    Cell(Value),
    Iterator(Box<table::Cursor>),
    #[cfg(feature = "aot-fiber")]
    Fiber(Box<fiber::Fiber>),
    /// A compiled regular expression: native state, with its source and flags as edges.
    #[cfg(feature = "aot-regex")]
    Regex(Box<library::regex::Compiled>),
    /// Raw bytes with no edges.
    #[cfg(feature = "aot-buffer")]
    Bytes(table::Items<u8>),
    #[cfg(feature = "aot-buffer")]
    Backing(Box<typed::Backing>),
    /// A window of a buffer read as numbers of one kind, with the buffer and prototype as edges.
    #[cfg(feature = "aot-buffer")]
    Typed(Box<typed::Typed>),
    /// A position in a buffer or a list of numbers, read and written as numbers of any kind.
    #[cfg(feature = "aot-buffer")]
    Memory(Box<memory::Memory>),
    /// An integer beyond 64 bits, with no edges. Never holds a value that fits INT.
    #[cfg(feature = "aot-bigint")]
    Big(lumen_common::bigint::BigInt),
    /// Immutable bytes with no edges.
    #[cfg(feature = "aot-buffer")]
    Frozen(Vec<u8>),
}

impl Object {
    /// Full trace for records, lists, cells and buffer storage. False,
    /// with nothing done, if a general traversal is needed.
    #[cfg(not(feature = "aot-specialize"))]
    #[inline(always)]
    pub(super) fn trace_record<V: Visitor<Payload>>(&self, shape: u64, visitor: &mut V) -> bool {
        let owned;
        let (fields, proto) = match self {
            Self::Bare(b) => (b.fields(), b.prototype()),
            Self::Cell(v) => (core::slice::from_ref(v), core::ptr::null()),
            #[cfg(feature = "aot-buffer")]
            Self::Bytes(_) | Self::Backing(_) | Self::Frozen(_) => return true,
            #[cfg(feature = "aot-buffer")]
            Self::Typed(t) => {
                for target in t.edges().filter_map(Value::payload) { visitor.strong(target); }
                return true;
            }
            Self::List(items) => {
                owned = items.owned();
                (&*owned, core::ptr::null())
            }
            Self::Table(t) => match t.record(shape) {
                Some(held) => held,
                None => return false,
            },
            _ => return false,
        };
        for target in fields.iter().filter_map(Value::payload) { visitor.strong(target); }
        // SAFETY: the table keeps its prototype alive.
        if let Some(proto) = unsafe { proto.as_ref() } { visitor.strong(proto); }
        true
    }

    /// Drop all that an object owns that is a record of the shape `shape`, see [`Table::record`], or that is a list
    /// without a table. False, with nothing done, for others.
    ///
    /// # Safety
    /// The object is dying, and nothing of it is dropped or used after that.
    #[inline(always)]
    pub(super) unsafe fn drop_record(&self, shape: u64, mut later: impl FnMut(Gc<Payload>)) -> bool {
        let record = match self {
            Self::Bare(b) => Some((b.fields(), b.prototype())),
            Self::List(items) => {
                for v in items.owned().iter() { core::ptr::read(v).let_go(&mut later); }
                table::Items::free(items);
                return true;
            }
            Self::Table(t) => t.record(shape),
            _ => None,
        };
        let Some((fields, proto)) = record else { return false };
        for v in fields { core::ptr::read(v).let_go(&mut later); }
        if !proto.is_null() { later(Gc::from_raw(proto)); }
        true
    }

    /// See [`GcPayload::wait`](crate::heap::GcPayload::wait).
    ///
    /// # Safety
    /// This is of the dying `object`, the module that made it is open, and `shape` is its [`abi::RECORD_SHAPE`].
    #[inline(always)]
    pub(super) unsafe fn wait(&mut self, object: *const GcBox<Payload>, shape: u64, later: impl FnMut(Gc<Payload>)) -> bool {
        match self {
            Self::Bare(b) => b.wait(shape, later),
            Self::Table(t) => t.wait(object, later),
            _ => false,
        }
    }

    /// See [`GcPayload::let_go`](crate::heap::GcPayload::let_go).
    ///
    /// # Safety
    /// As for [`Object::drop_record`].
    #[inline(always)]
    pub(super) unsafe fn let_go(&self, mut later: impl FnMut(Gc<Payload>)) {
        let words = match self {
            Self::Bare(b) => b.fields(),
            Self::List(items) => items,
            Self::Table(t) => &t.items,
            _ => return,
        };
        for v in words { core::ptr::read(v).let_go(&mut later); }
    }

    pub(super) fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        match self {
            Self::Table(t) => t.trace(from, limit, visitor),
            Self::Bare(b) => b.trace(from, limit, visitor),
            Self::List(items) => trace(items.owned().iter(), from, limit, visitor),
            Self::Function(f) => trace(f.edges(), from, limit, visitor),
            Self::Cell(v) => trace(core::iter::once(v), from, limit, visitor),
            Self::Iterator(i) => i.trace(from, limit, visitor),
            #[cfg(feature = "aot-fiber")]
            Self::Fiber(f) => f.trace(from, limit, visitor),
            #[cfg(feature = "aot-regex")]
            Self::Regex(r) => trace(r.edges(), from, limit, visitor),
            #[cfg(feature = "aot-buffer")]
            Self::Typed(t) => trace(t.edges(), from, limit, visitor),
            #[cfg(feature = "aot-buffer")]
            Self::Memory(m) => trace(m.edges(), from, limit, visitor),
            #[cfg(feature = "aot-buffer")]
            Self::Bytes(_) | Self::Backing(_) => None,
            #[cfg(feature = "aot-bigint")]
            Self::Big(_) => None,
            #[cfg(feature = "aot-buffer")]
            Self::Frozen(_) => None,
        }
    }
}

/// Visit `limit` edges starting at number `from`. Returns where to continue.
pub(super) fn trace<'a, V: Visitor<Payload>>(
    edges: impl Iterator<Item = &'a Value>, from: usize, limit: usize, visitor: &mut V,
) -> Option<usize> {
    crate::collect::trace_slice(edges, from, limit, |value| {
        if let Some(target) = value.payload() { visitor.strong(target); }
    })
}

/// One decoded function record of the image.
pub struct FunctionInfo {
    pub body: Cell<Option<Body>>,
    pub name: u32,
    pub flags: u32,
    pub registers: u16,
    pub params: u16,
    pub required: u16,
    pub upvalues: u16,
    pub names: Vec<u32>,
    /// How many of the first parameters cannot be named, and how many of the last ones can only be.
    pub only_positional: u16,
    pub only_named: u16,
    /// The constant of the default of each parameter, [`abi::NONE`] for none. Without any default it is empty.
    pub defaults: Vec<u32>,
}

/// One active compiled call, laid out as [`abi::Frame`]. Registers start at `base` in the stack
/// and `varargs` values sit directly below them, so the activation owns the stack range
/// `base - varargs .. base + registers + SCRATCH`.
#[repr(C)]
pub struct Activation {
    pub function: Value,
    /// The class whose construction made the call, for a function with `READS_NEW_TARGET`. Otherwise NIL.
    pub target: Value,
    pub base: u32,
    pub varargs: u32,
    /// Arguments the call supplied, before defaults and dropping.
    pub given: u32,
    pub info: u32,
    /// Destination register and result count operand (`c` of Call) of the
    /// call in progress, for delivering results after a suspension.
    pub site: [u32; 2],
}

const _: () = assert!(
    core::mem::size_of::<Activation>() == core::mem::size_of::<abi::Frame>()
        && core::mem::offset_of!(Activation, target) == core::mem::offset_of!(abi::Frame, target)
        && core::mem::offset_of!(Activation, base) == core::mem::offset_of!(abi::Frame, base)
        && core::mem::offset_of!(Activation, varargs) == core::mem::offset_of!(abi::Frame, varargs)
        && core::mem::offset_of!(Activation, given) == core::mem::offset_of!(abi::Frame, given)
        && core::mem::offset_of!(Activation, info) == core::mem::offset_of!(abi::Frame, info)
        && core::mem::offset_of!(Activation, site) == core::mem::offset_of!(abi::Frame, dest)
);

/// The activations, innermost last, kept in records compiled code can push and pop itself:
/// [`abi::CallStack`] says where they and the registers are.
pub struct Activations {
    stack: core::cell::UnsafeCell<abi::CallStack>,
    records: core::cell::UnsafeCell<Vec<core::mem::MaybeUninit<Activation>>>,
    sites: core::cell::UnsafeCell<Vec<abi::Site>>,
    callees: core::cell::UnsafeCell<Vec<abi::Callee>>,
    /// What [`abi::CallStack::library`] points to. The tables that can change it have it too.
    pub(in crate::managed::dynamic) library: lumen_common::shared::Shared<[lumen_common::shared::Word; abi::LIBRARY_WORDS]>,
    /// How many activations the native stack surely takes.
    most: Cell<u64>,
    flag: RefCell<()>,
}

/// The live activations, read.
pub struct Records<'a> {
    _flag: core::cell::Ref<'a, ()>,
    items: &'a [Activation],
}

impl core::ops::Deref for Records<'_> {
    type Target = [Activation];
    fn deref(&self) -> &[Activation] { self.items }
}

/// The live activations, changed.
pub struct RecordsMut<'a> {
    _flag: core::cell::RefMut<'a, ()>,
    owner: &'a Activations,
}

impl Activations {
    fn new() -> Self {
        let stack = abi::CallStack {
            cells: 0, top: 0, end: 0, frames: 0, depth: 0, room: 0, limit: 0, sites: 0, site_count: 0, marked: 0, constants: 0,
            methods: 0, method_count: 0, changes: table::changes_address(),
            globals: 0, global_count: 0, writes: table::writes_address(), rules: 0, callees: 0, result: 0, lookups: 0, lookup_mask: 0, births: 0, closures: 0, literals: 0, literal_count: 0, lists: 0, burial: table::burial(), prototype: table::PROTOTYPE, kind: table::KIND, statics: 0, library: 0, walk: table::walk(), ready: [abi::NONE; 2], places: 0, absent: Word::NIL,
        };
        // Nobody relies on a member yet, and nothing was put in the place of how values are gone over or of a method.
        let library = lumen_common::shared::Shared::new([0, 1, u32::MAX].map(lumen_common::shared::Word::new));
        let stack = abi::CallStack { library: library.as_ptr() as usize as u64, ..stack };
        Self {
            library, stack: core::cell::UnsafeCell::new(stack), records: core::cell::UnsafeCell::new(Vec::new()),
            sites: core::cell::UnsafeCell::new(Vec::new()), callees: core::cell::UnsafeCell::new(Vec::new()), most: Cell::new(0), flag: RefCell::new(()),
        }
    }
    /// Use `cells` as the register stack, keeping `room` words for errors from direct calls. The first `statics` of
    /// them are no registers.
    fn bind(&mut self, cells: &[core::cell::UnsafeCell<Value>], room: usize, constants: &[Value], statics: usize) {
        let stack = self.stack.get_mut();
        stack.statics = cells.as_ptr() as usize as u64;
        stack.top = statics as u64;
        stack.cells = cells.as_ptr() as usize as u64;
        stack.end = cells.len().saturating_sub(room) as u64;
        stack.constants = constants.as_ptr() as usize as u64;
    }
    /// What compiled code reads and changes.
    pub fn header(&self) -> *mut abi::CallStack { self.stack.get() }
    /// The rule set compiled code recorded last, and set it.
    pub fn rule_set(&self) -> u64 {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).rules }
    }
    pub fn set_rule_set(&self, set: u64) {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).rules = set }
    }
    fn depth(&self) -> usize {
        // SAFETY: compiled code changes the header only while it runs, never during a borrow.
        unsafe { (*self.stack.get()).depth as usize }
    }
    /// Physical record space, independent of the native nesting limit.
    #[inline]
    fn has_room(&self, more: usize) -> bool {
        // SAFETY: as in `depth`. Growth publishes the new record count in `room`.
        let stack = unsafe { &*self.stack.get() };
        more <= (stack.room - stack.depth) as usize
    }
    pub fn top(&self) -> usize {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).top as usize }
    }
    pub fn set_top(&self, top: usize) {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).top = top as u64 }
    }
    /// Depth of the activation whose own frame a handler added to the trace, or 0, and set it.
    pub fn marked(&self) -> usize {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).marked as usize }
    }
    pub fn set_marked(&self, depth: usize) {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).marked = depth as u64 }
    }
    /// Let compiled code push activations until `most` are live, where there is room for them. Returns how many it
    /// was before.
    pub fn set_most(&self, most: u64) -> u64 {
        // SAFETY: as in `depth`.
        let stack = unsafe { &mut *self.stack.get() };
        stack.limit = most.min(stack.room);
        self.most.replace(most)
    }
    /// Whether compiled code may enter one more function itself.
    pub fn may_nest(&self) -> bool {
        // SAFETY: as in `depth`.
        unsafe { (*self.stack.get()).depth < (*self.stack.get()).limit }
    }
    fn items(&self) -> &[Activation] {
        // SAFETY: the records below the depth are live and initialized.
        unsafe { core::slice::from_raw_parts((*self.records.get()).as_ptr().cast::<Activation>(), self.depth()) }
    }
    /// Set what compiled code finds for call site `site`. A record past the ones kept that
    /// memory has no room for stays absent, which compiled code treats as a zero record.
    pub fn set_site(&self, site: usize, record: abi::Site) {
        // SAFETY: compiled code reads the records only between services, and this runs in one.
        let sites = unsafe { &mut *self.sites.get() };
        if sites.get(site).is_some_and(|s| (s.function, s.body, s.size, s.info, s.passes, s.spare)
            == (record.function, record.body, record.size, record.info, record.passes, record.spare)) { return; }
        if sites.len() <= site {
            if sites.try_reserve(site + 1 - sites.len()).is_err() { return; }
            sites.resize(site + 1, abi::Site::EMPTY);
        }
        sites[site] = record;
        let (at, count) = (sites.as_ptr() as usize as u64, sites.len() as u64);
        // SAFETY: as above.
        let stack = unsafe { &mut *self.stack.get() };
        (stack.sites, stack.site_count) = (at, count);
    }
    /// Tell compiled code how to enter function `index` of the `count` the module has. False when
    /// memory ran out.
    pub fn set_callee(&self, count: usize, index: usize, record: abi::Callee) -> bool {
        // SAFETY: the host gives the bodies before it runs any of them, so nothing reads the records.
        let callees = unsafe { &mut *self.callees.get() };
        if callees.len() < count {
            if callees.try_reserve_exact(count - callees.len()).is_err() { return false; }
            callees.resize(count, abi::Callee::NONE);
        }
        let Some(kept) = callees.get_mut(index) else { return false };
        *kept = record;
        let at = callees.as_ptr() as usize as u64;
        // SAFETY: as above.
        unsafe { (*self.stack.get()).callees = at };
        true
    }
    /// The [`abi::Callee::quick`] entry of function `index` for exactly `given` arguments.
    pub fn quick(&self, index: usize, given: usize) -> Option<abi::QuickEntry> {
        // SAFETY: the host gives the entries before it runs any code, so nothing changes the records now.
        let record = unsafe { &*self.callees.get() }.get(index)?;
        if record.quick == 0 || record.passes != 0 || record.quick_given as usize != given { return None; }
        // SAFETY: what `lumen_v1_module_code` was given, an entry of that signature.
        Some(unsafe { core::mem::transmute::<usize, abi::QuickEntry>(record.quick as usize) })
    }
    /// The [`abi::Callee::quick`] entry of function `index` for a call that gives a receiver alone.
    pub fn quick_received(&self, index: usize) -> Option<abi::QuickEntry> {
        // SAFETY: as in `quick`.
        let record = unsafe { &*self.callees.get() }.get(index)?;
        if record.quick == 0 || record.passes != 1 || record.quick_given != 1 { return None; }
        // SAFETY: as in `quick`.
        Some(unsafe { core::mem::transmute::<usize, abi::QuickEntry>(record.quick as usize) })
    }
    /// Tell compiled code the [`abi::Callee::quick`] entry of function `index`, whose record it has.
    pub fn set_quick(&self, index: usize, quick: u64) {
        // SAFETY: as in `set_callee`.
        let callees = unsafe { &mut *self.callees.get() };
        if let Some(kept) = callees.get_mut(index).filter(|kept| kept.body != 0) { kept.quick = quick; }
    }
    /// Tell compiled code where the method records are now.
    pub(in crate::managed::dynamic) fn set_methods(&self, sites: &[MethodSite]) {
        // SAFETY: compiled code reads the header only between services, and this runs in one.
        let stack = unsafe { &mut *self.stack.get() };
        (stack.methods, stack.method_count) = (sites.as_ptr() as usize as u64, sites.len() as u64);
    }
    /// Tell compiled code where the lookup records are. Their number is a power of two.
    pub(in crate::managed::dynamic) fn set_lookups(&self, records: &[LookupSite]) {
        // SAFETY: as for `set_methods`.
        let stack = unsafe { &mut *self.stack.get() };
        (stack.lookups, stack.lookup_mask) = (records.as_ptr() as usize as u64, records.len() as u64 - 1);
    }
    /// Tell compiled code where the [`abi::Birth::COUNT`] records of classes are.
    pub(in crate::managed::dynamic) fn set_births(&self, records: &[abi::Birth]) {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).births = records.as_ptr() as usize as u64 };
    }
    /// Tell compiled code where the records of closures are, one more than [`abi::CLOSURE_CAPTURES`].
    pub(in crate::managed::dynamic) fn set_closures(&self, records: &[abi::Birth]) {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).closures = records.as_ptr() as usize as u64 };
    }
    /// Tell compiled code where the records of what the program writes with names are now.
    pub(in crate::managed::dynamic) fn set_literals(&self, records: &[abi::Birth]) {
        // SAFETY: as for `set_methods`.
        let stack = unsafe { &mut *self.stack.get() };
        (stack.literals, stack.literal_count) = (records.as_ptr() as usize as u64, records.len() as u64);
    }

    #[cfg(test)]
    pub(in crate::managed::dynamic) fn stack_lists(&self) -> u64 {
        // SAFETY: as in `set_lists`.
        unsafe { (*self.stack.get()).lists }
    }

    /// Tell compiled code where the lists that died wait.
    pub(in crate::managed::dynamic) fn set_lists(&self, spares: &[abi::Spares]) {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).lists = spares.as_ptr() as usize as u64 };
    }
    /// See [`abi::CallStack::ready`]: that of maps, or of sets.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(in crate::managed::dynamic) fn ready(&self, set: bool) -> u32 {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).ready[usize::from(set)] }
    }
    #[cfg(target_pointer_width = "64")]
    pub(in crate::managed::dynamic) fn set_ready(&self, set: bool, token: u32) {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).ready[usize::from(set)] = token };
    }
    /// Tell compiled code where [`State::places`] is, which stays there.
    fn set_places(&self, address: u64) {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).places = address };
    }
    #[cfg(test)]
    fn places(&self) -> u64 {
        // SAFETY: as for `set_methods`.
        unsafe { (*self.stack.get()).places }
    }
    /// Tell compiled code where the global records are now.
    pub(in crate::managed::dynamic) fn set_globals(&self, sites: &[GlobalSite]) {
        // SAFETY: as for `set_methods`.
        let stack = unsafe { &mut *self.stack.get() };
        (stack.globals, stack.global_count) = (sites.as_ptr() as usize as u64, sites.len() as u64);
    }
    pub fn borrow(&self) -> Records<'_> { Records { _flag: self.flag.borrow(), items: self.items() } }
    pub fn try_borrow(&self) -> Result<Records<'_>, core::cell::BorrowError> {
        Ok(Records { _flag: self.flag.try_borrow()?, items: self.items() })
    }
    pub fn borrow_mut(&self) -> RecordsMut<'_> { RecordsMut { _flag: self.flag.borrow_mut(), owner: self } }
}

impl Drop for Activations {
    fn drop(&mut self) {
        let depth = self.depth();
        for record in &mut self.records.get_mut()[..depth] {
            // SAFETY: the record is live; the depth drops to zero below.
            unsafe { record.assume_init_drop() };
        }
        self.stack.get_mut().depth = 0;
    }
}

impl RecordsMut<'_> {
    fn stack(&self) -> &mut abi::CallStack {
        // SAFETY: the mutable borrow excludes every other use of the header from Rust.
        unsafe { &mut *self.owner.stack.get() }
    }
    fn records(&self) -> &mut Vec<core::mem::MaybeUninit<Activation>> {
        // SAFETY: as in `stack`.
        unsafe { &mut *self.owner.records.get() }
    }
    /// Make room for `more` records. False when memory ran out.
    #[inline]
    pub fn try_reserve(&mut self, more: usize) -> bool {
        self.owner.has_room(more) || self.grow(more, None).is_ok()
    }
    /// Compiled calls supply their context so a failed allocation gets one retry.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, more: usize, ctx: Option<&Context>) -> Res<()> {
        let depth = self.stack().depth as usize;
        let records = self.records();
        let wanted = (depth + more).max(records.len() * 2).max(16);
        let extra = wanted - records.len();
        if records.try_reserve_exact(extra).is_err() {
            ctx.ok_or(RESOURCE)?.retry_storage(|| records.try_reserve_exact(extra).ok())?;
        }
        records.resize_with(wanted, core::mem::MaybeUninit::uninit);
        let (frames, room) = (records.as_ptr() as usize as u64, records.len() as u64);
        let most = self.owner.most.get();
        let stack = self.stack();
        (stack.frames, stack.room, stack.limit) = (frames, room, most.min(room));
        Ok(())
    }
    /// Push an activation. False when memory ran out.
    pub fn push(&mut self, activation: Activation) -> bool {
        if !self.try_reserve(1) { return false; }
        self.push_reserved(activation);
        true
    }
    /// Keep ownership of the activation until there is room for it.
    #[inline]
    fn push_with_retry(&mut self, ctx: &Context, activation: Activation) -> Res<()> {
        if !self.owner.has_room(1) { self.grow(1, Some(ctx))?; }
        self.push_reserved(activation);
        Ok(())
    }
    #[inline]
    fn push_reserved(&mut self, activation: Activation) {
        let depth = self.stack().depth as usize;
        self.records()[depth].write(activation);
        self.stack().depth += 1;
    }
    pub fn pop(&mut self) -> Option<Activation> {
        let depth = (self.stack().depth as usize).checked_sub(1)?;
        self.stack().depth = depth as u64;
        // SAFETY: the record was live and no longer counts.
        Some(unsafe { self.records()[depth].assume_init_read() })
    }
    /// Push every activation of `items` after room was made for them.
    pub fn extend(&mut self, items: impl IntoIterator<Item = Activation>) {
        for item in items { let _ = self.push(item); }
    }
    /// Move the activations from `depth` up behind those in `out`.
    pub fn drain_into(&mut self, depth: usize, out: &mut Vec<Activation>) {
        let live = self.stack().depth as usize;
        out.reserve(live.saturating_sub(depth));
        for i in depth..live {
            // SAFETY: each live record is read once; the depth drops below them next.
            out.push(unsafe { self.records()[i].assume_init_read() });
        }
        self.stack().depth = depth.min(live) as u64;
    }
}

impl core::ops::Deref for RecordsMut<'_> {
    type Target = [Activation];
    fn deref(&self) -> &[Activation] { self.owner.items() }
}

impl core::ops::DerefMut for RecordsMut<'_> {
    fn deref_mut(&mut self) -> &mut [Activation] {
        let depth = self.stack().depth as usize;
        // SAFETY: the records below the depth are live; the borrow is exclusive.
        unsafe { core::slice::from_raw_parts_mut(self.records().as_mut_ptr().cast::<Activation>(), depth) }
    }
}

/// Registers past `FunctionInfo::registers` that compiled code may use, with the one the
/// runtime reads: [`abi::POSITION`].
pub const SCRATCH: usize = abi::SCRATCH as usize;
const _: () = assert!((abi::POSITION as usize) < SCRATCH && (abi::SITE as usize) < SCRATCH);

/// Immutable module data, decoded once.
pub struct Module {
    pub rules: Rules,
    /// The rule sets that functions and operations follow instead of `rules`: set `k` of the
    /// compiled code is `rules` for 0, else `sets[k - 1]`. Empty for a program with one set.
    pub sets: Vec<Rules>,
    pub constants: Vec<Value>,
    pub functions: Vec<FunctionInfo>,
    /// Text constant and byte range per function. Empty unless the image kept source.
    pub sources: Vec<[u32; 3]>,
    /// Sorted by kind then by constant text at open.
    pub methods: Vec<(u8, u32, u32)>,
    /// A bit for each of them that only lists have.
    pub of_lists: [u64; OF_LISTS],
    pub unnamed: image::Unnamed,
    pub hooks: [u32; abi::HOOKS],
    pub kind_names: Vec<(u8, u32)>,
    pub errors: Vec<(u32, u32)>,
    pub exports: Vec<u32>,
    /// Text constants spelling the callee of each call site.
    pub callees: Vec<u32>,
    /// What is remembered about each constant as a name.
    pub hints: Vec<NameHint>,
    /// `(constant << 8 | receiver kind, method word)` of recent method lookups, see `t_method_word`.
    pub found: [Cell<(u32, u32)>; FOUND],
}

/// Entries of [`Module::found`].
pub const FOUND: usize = 64;

/// Words of [`Module::of_lists`].
pub const OF_LISTS: usize = 16;

/// A constant text as the name of a global or field.
#[derive(Clone)]
pub struct NameHint {
    pub hash: u64,
    /// Where the global was last found, or `u32::MAX`.
    pub global: Cell<u32>,
    /// Where a field of that name was last found in its table, or `u32::MAX`.
    pub field: Cell<u32>,
    /// How often a read of a field of that name from a place that keeps nothing asked to keep what it found.
    pub asked: Cell<u32>,
    /// The prototypes, each with the closed bit and the count of changes, at which adding a field of
    /// that name to an object was found to be a plain store. See [`Context::t_add_known`].
    pub adds: RefCell<Vec<(Value, bool, u32)>>,
    /// The shapes such adds grew from, by address, and the shapes they led to.
    pub(in crate::managed::dynamic) steps: RefCell<Vec<(u64, alloc::rc::Rc<table::Shape>)>>,
    /// The kinds and the shapes of the literals whose first key was this name.
    pub(in crate::managed::dynamic) literals: RefCell<Vec<(u32, alloc::rc::Rc<table::Shape>)>>,
}

impl NameHint {
    fn new(hash: u64) -> Self {
        Self {
            hash, global: Cell::new(u32::MAX), field: Cell::new(u32::MAX), asked: Cell::new(0), adds: RefCell::new(Vec::new()),
            steps: RefCell::new(Vec::new()), literals: RefCell::new(Vec::new()),
        }
    }
}

/// Keys made as the program ran that count as names of it, too. Their indices start at [`MadeNames::FIRST`], and they
/// last as long as the program does, so there are only [`MadeNames::MOST`].
#[derive(Default)]
pub struct MadeNames {
    count: Cell<usize>,
    /// How many of them are symbols, which get their name before anything has them for a key.
    symbols: Cell<usize>,
    /// The hash and index of each, by hash.
    order: RefCell<Vec<(u64, u32)>>,
    parts: [core::cell::OnceCell<Box<[core::cell::OnceCell<(Value, NameHint)>]>>; Self::PARTS],
}

impl MadeNames {
    const PARTS: usize = 16;
    const PART: usize = 64;
    const MOST: usize = Self::PARTS * Self::PART;
    const FIRST: u32 = 1 << (31 - abi::TEXT_NAME_SHIFT);
    const LONGEST: usize = 64;

    fn get(&self, index: u32) -> Option<&(Value, NameHint)> {
        let at = index.checked_sub(Self::FIRST)? as usize;
        self.parts.get(at / Self::PART)?.get()?.get(at % Self::PART)?.get()
    }

    /// `key`, of hash `hash`, as the name that it is from now on. None when there is no room for more.
    fn add(&self, mut key: Value, hash: u64) -> Option<Value> {
        let at = self.count.get();
        if at >= Self::MOST { return None; }
        let mut order = self.order.borrow_mut();
        order.try_reserve(1).ok()?;
        let part = &self.parts[at / Self::PART];
        if part.get().is_none() {
            let mut names = Vec::new();
            names.try_reserve_exact(Self::PART).ok()?;
            names.resize_with(Self::PART, core::cell::OnceCell::new);
            let _ = part.set(names.into_boxed_slice());
        }
        let index = Self::FIRST + at as u32;
        key.0.name_constant(index as usize);
        part.get()?[at % Self::PART].set((key.clone(), NameHint::new(hash))).ok()?;
        self.count.set(at + 1);
        let place = order.partition_point(|n| n.0 < hash);
        order.insert(place, (hash, index));
        Some(key)
    }

    /// Whether `key` is such a name.
    fn has(key: &Value) -> bool { key.is_text() && key.0.aux >> abi::TEXT_NAME_SHIFT > Self::FIRST }

    fn find(&self, ctx: &Context, key: &Value, hash: u64) -> Option<Value> {
        let order = self.order.borrow();
        // Both operands are interned text candidates. Comparing names cannot
        // require structural equality, iteration or user-defined hooks.
        let same = |name: &Value| name.tag() == key.tag()
            && text::is_symbol(name) == text::is_symbol(key)
            && (name.same(key) || ctx.text_bytes_equal(name, key));
        order[order.partition_point(|n| n.0 < hash)..].iter().take_while(|n| n.0 == hash)
            .filter_map(|n| self.get(n.1)).map(|n| &n.0).find(|name| same(name)).cloned()
    }

    /// Whether another key of this length can become a name.
    fn takes(&self, key: &Value) -> bool {
        self.count.get() < Self::MOST
            && (key.tag() == abi::SHORT || key.with_text(|t| t.buffer.len() <= Self::LONGEST) == Some(true))
    }
}

/// The names that texts made as the program ran spelled last, so that the next such text finds its name by its bytes. An entry is one more than the index of a name, and 0 for none.
pub struct ReadNames([Cell<u32>; Self::PLACES]);

impl Default for ReadNames {
    fn default() -> Self { Self([const { Cell::new(0) }; Self::PLACES]) }
}

impl ReadNames {
    const PLACES: usize = match crate::heap::PROFILE {
        crate::heap::Profile::Minimal => 32,
        _ => 512,
    };

    fn place(&self, name: &[u8]) -> &Cell<u32> {
        let last = name.len().wrapping_sub(1);
        let hash = [0, last / 2, last.wrapping_sub(2), last.wrapping_sub(1), last].iter()
            .fold(name.len(), |hash, &at| hash.wrapping_mul(31).wrapping_add(usize::from(name.get(at).copied().unwrap_or(0))));
        &self.0[hash % Self::PLACES]
    }
}

/// The most entries of each list a [`NameHint`] keeps.
const HINTED: usize = 4;

/// Put `new` in a list of a [`NameHint`]: in the place of the entry that `same` accepts, else of the
/// oldest when the list is full. Gives back what the list keeps no more, to drop outside its borrow.
pub(in crate::managed::dynamic) fn keep_hint<T>(list: &RefCell<Vec<T>>, new: T, same: impl Fn(&T) -> bool) -> Option<T> {
    let mut list = list.borrow_mut();
    if let Some(at) = list.iter().position(same) { return Some(core::mem::replace(&mut list[at], new)); }
    if list.len() < HINTED {
        if list.try_reserve(1).is_err() { return Some(new); }
        list.push(new);
        return None;
    }
    list.rotate_left(1);
    Some(core::mem::replace(&mut list[HINTED - 1], new))
}

/// Retain the spelling of a built-in global and its last position, never
/// the prototype itself. Global values may change without moving an entry.
struct ExtensionName {
    kind: u8,
    units: u32,
    name: Value,
    at: usize,
    /// The count of changes to the globals when they did not have that name, else `u32::MAX`.
    none: u32,
}

/// Mutable state of this tier. Present after `lumen_v1_module_open`.
pub struct State {
    pub module: Module,
    /// Part of the external storage estimate that can be recounted in heap boxes.
    #[cfg(feature = "aot-buffer")]
    buffered: Cell<usize>,
    #[cfg(feature = "aot-buffer")]
    released: alloc::rc::Rc<typed::Released>,
    /// Names to values. A MAP table.
    pub globals: Value,
    extensions: RefCell<Vec<ExtensionName>>,
    descriptors: core::cell::OnceCell<table::described::Names>,
    /// The statics of the program and then the registers. Fixed capacity, so addresses stay stable during a call.
    pub stack: Box<[core::cell::UnsafeCell<Value>]>,
    pub activations: Activations,
    pub pack: RefCell<Vec<Value>>,
    /// The thrown value while THROWN_VALUE is pending.
    pub raised: RefCell<Value>,
    /// Names of the traced frames the pending exception left, innermost first.
    pub frames: RefCell<Vec<Value>>,
    /// Where numbers are spelled on their way into a text, kept to spare an allocation each.
    pub shown: RefCell<alloc::string::String>,
    #[cfg(feature = "aot-regex")]
    patterns: library::regex::Programs,
    /// Named arguments for the next activation of a function that takes both varargs and a
    /// named-argument map. NIL when there are none.
    pub named: RefCell<Value>,
    /// The class being constructed while the constructor is about to be entered, when `constructing`.
    /// The first activation takes it.
    pub target: RefCell<Value>,
    pub constructing: Cell<bool>,
    /// A failure was recorded by `RecordFailure`: the host entry that returns next reports it.
    pub failed: Cell<bool>,
    /// The first message `RecordFailure` was given.
    pub failure: RefCell<Option<alloc::string::String>>,
    /// State of the generator behind `RandomNext`. Zero until seeded.
    pub random: Cell<u64>,
    /// Keys made by `UniqueKey` so far.
    pub unique: Cell<u64>,
    /// The pack holds every result of the intrinsic that just returned.
    pub spread: Cell<bool>,
    /// Position prefix and message variant with its operands of the error raised last.
    /// The error for an exhausted stack is being built.
    pub overflowing: Cell<bool>,
    pub site: RefCell<Option<alloc::string::String>>,
    pub detail: RefCell<(u32, Vec<alloc::string::String>)>,
    /// Activation depth at which a native runs directly under a protected call, or `usize::MAX`.
    pub direct: Cell<usize>,
    /// The intrinsic running last, named in argument errors.
    pub native: Cell<u32>,
    /// Counts the changes to classes that invalidate the guard bits cached in their tables.
    pub epoch: Cell<u32>,
    /// The empty shapes that maps and objects grow their fields from.
    pub(in crate::managed::dynamic) roots: [alloc::rc::Rc<table::Shape>; 2],
    /// The names of the program by hash, once a text that is none of them was to become a field.
    names: core::cell::OnceCell<Vec<(u64, u32)>>,
    made_names: MadeNames,
    read_names: ReadNames,
    /// The shape of each layout constant, by its index, which the program keeps until it ends.
    pub(in crate::managed::dynamic) layouts: RefCell<Vec<Option<alloc::rc::Rc<table::Shape>>>>,
    /// Last token issued for a receiver's own native fields. Never wraps.
    #[cfg(target_pointer_width = "64")]
    own_native: Cell<u32>,
    /// The tokens that maps and sets without a prototype share while no entry is named like a method
    /// of the library, or 0 before the first. See `Context::library_version`.
    #[cfg(target_pointer_width = "64")]
    library_tokens: [Cell<u32>; 2],
    /// The names the library gives containers and objects, and the hooks.
    library_names: core::cell::OnceCell<table::NameSet>,
    /// The state of the globals in which nothing that all objects inherit is named like a whole number.
    numberless: Cell<u32>,
    /// What each method call site of compiled code found last, by site.
    pub(in crate::managed::dynamic) methods: RefCell<Vec<MethodSite>>,
    /// By the same places as `methods`: what reads of fields found that no shape holds.
    pub(in crate::managed::dynamic) reads: RefCell<Vec<table::Known>>,
    /// What reads of the fields of a shape gave, at the places [`abi::Lookup::index`] gives them.
    pub(in crate::managed::dynamic) lookups: RefCell<table::Lookups>,
    pub(in crate::managed::dynamic) places: table::Places,
    /// For maps and for sets.
    pub(in crate::managed::dynamic) unhooked: [RefCell<table::Unhooked>; 2],
    /// Likewise, whether what they inherit from has no name of the library.
    pub(in crate::managed::dynamic) inherited: [RefCell<table::Unhooked>; 2],
    /// Counts the adds that a store of compiled code still knew another one than.
    pub(in crate::managed::dynamic) other_adds: Cell<u32>,
    /// What each global compiled code read was, by the constant naming it.
    pub(in crate::managed::dynamic) global_sites: RefCell<Vec<GlobalSite>>,
    /// The text `prototype`, made once for languages whose instances inherit from that field.
    pub(in crate::managed::dynamic) prototype: RefCell<Value>,
    /// The constructions kept, each at the place its class names in [`Table::made`].
    pub(in crate::managed::dynamic) made: RefCell<Vec<Made>>,
    /// Those that compiled code begins itself.
    pub(in crate::managed::dynamic) births: RefCell<table::Births>,
    /// The closures that compiled code makes itself.
    pub(in crate::managed::dynamic) closures: RefCell<table::Images>,
    /// The records with names that it makes itself.
    pub(in crate::managed::dynamic) literals: RefCell<table::Images>,
    /// What waits to be another object.
    pub(in crate::managed::dynamic) spares: table::Spares,
    pub(in crate::managed::dynamic) joins: table::Joins,
    /// The place in `made` that gives way next.
    pub(in crate::managed::dynamic) made_next: Cell<usize>,
    /// What each call site of compiled code called last, by site.
    pub(in crate::managed::dynamic) calls: RefCell<Vec<CallSite>>,
    /// What the generator that just finished returned, for the STOPPED error that reports it.
    pub returned: RefCell<Value>,
    /// The key a missing-key error is about, for the error object that reports it.
    pub culprit: RefCell<Value>,
    #[cfg(feature = "aot-fiber")]
    pub fibers: fiber::Scheduler,
    /// The native modules the program asked for.
    #[cfg(feature = "aot-bind")]
    pub bound: bind::Bound,
}

impl State {
    /// The first register no activation holds.
    pub fn top(&self) -> usize { self.activations.top() }
    pub fn set_top(&self, top: usize) { self.activations.set_top(top) }
}

impl Context {
    /// The open module. Compiled code only runs with one.
    pub(super) fn state(&self) -> &State {
        self.dynamic.get().expect("no open module")
    }
    /// The rules of the operation that runs: those the innermost activation recorded, or the
    /// module's when the program has one set or nothing runs.
    #[inline]
    pub(super) fn rules(&self) -> Rules {
        let state = self.state();
        if state.module.sets.is_empty() { state.module.rules } else { self.recorded_rules(state) }
    }
    #[cold]
    fn recorded_rules(&self, state: &State) -> Rules {
        let module = &state.module;
        match state.activations.rule_set() {
            0 => module.rules,
            k => module.sets.get(k as usize - 1).copied().unwrap_or(module.rules),
        }
    }
    /// The constant or the name with this index.
    pub(super) fn constant(&self, index: u32) -> &Value {
        let state = self.state();
        match state.made_names.get(index) {
            Some((name, _)) => name,
            None => &state.module.constants[index as usize],
        }
    }

    /// The symbol `key` as a name of the program, unless it is long or that has too many.
    pub(super) fn named_symbol(&self, key: Value) -> Value {
        let Some(made) = self.dynamic.get().map(|state| &state.made_names).filter(|made| made.takes(&key)) else { return key };
        let hash = self.text_hash(&key);
        if let Some(name) = made.find(self, &key, hash) { return name; }
        if made.symbols.get() >= MadeNames::MOST / 2 { return key; }
        let Some(name) = made.add(key.clone(), hash) else { return key };
        made.symbols.set(made.symbols.get() + 1);
        name
    }

    /// Raise a runtime error of this kind.
    #[cfg_attr(feature = "aot-trace", track_caller)]
    pub(super) fn raise<T>(&self, kind: u32) -> Res<T> {
        #[cfg(feature = "aot-trace")]
        self.trace_raise(kind, core::panic::Location::caller(), &[]);
        self.note_raise(0, Vec::new());
        Err(self.fail(EXCEPTION, kind))
    }
    /// Raise `kind` with the operands a message template of `variant` names.
    #[cfg_attr(feature = "aot-trace", track_caller)]
    pub(super) fn raise_with<T>(&self, kind: u32, variant: u32, operands: Vec<alloc::string::String>) -> Res<T> {
        #[cfg(feature = "aot-trace")]
        self.trace_raise(kind, core::panic::Location::caller(), &operands);
        self.note_raise(variant, operands);
        Err(self.fail(EXCEPTION, kind))
    }
    fn note_raise(&self, variant: u32, operands: Vec<alloc::string::String>) {
        let Some(state) = self.dynamic.get() else { return };
        if self.rules().has(Rules::TRACE_FRAMES) { state.frames.borrow_mut().clear(); }
        *state.detail.borrow_mut() = (variant, operands);
        let site = self.position(1);
        *state.site.borrow_mut() = site;
    }
    /// Report where the runtime raised an error on the error channel.
    #[cfg(feature = "aot-trace")]
    fn trace_raise(&self, kind: u32, at: &core::panic::Location<'_>, operands: &[alloc::string::String]) {
        let info = self.state().activations.borrow().last().map(|a| a.info as usize);
        let name = info.and_then(|i| self.state().module.functions.get(i)).map(|f| f.name).filter(|n| *n != abi::NONE);
        let function = name.map(|n| self.constant(n).clone()).and_then(|v| self.display(&v, false).ok()).unwrap_or_default();
        self.write(1, alloc::format!("raise {kind:#x} at {at} in function {function} {operands:?}\n").as_bytes());
    }
    /// An exhausted budget. Handlers of the program never see it.
    pub(super) fn exhausted<T>(&self) -> Res<T> {
        // Some failures follow a partial mutation or a transfer of ownership.
        // Replaying the operation could duplicate effects. A payload may also
        // still be borrowed, so request collection at the next safe reservation.
        self.heap.set_due(0);
        Err(self.fail(RESOURCE, ALLOCATION))
    }
    /// A single request, for `what`, that no budget covers. Nothing was allocated for it yet.
    #[cold]
    pub(super) fn oversized<T>(&self, what: &str) -> Res<T> {
        if !self.rules().has(Rules::IMPOSSIBLE_SIZES_THROW) { return self.exhausted(); }
        self.raise_with(abi::DOMAIN, abi::MSG_OVERSIZE, alloc::vec![alloc::string::String::from(what)])
    }
    /// Raise a program value.
    pub(super) fn raise_value<T>(&self, value: Value) -> Res<T> {
        // `caught` stands HOLE in for a cancellation the program has no class for.
        if value.0.tag == abi::HOLE { return self.raise(abi::CANCELLED); }
        *self.state().raised.borrow_mut() = value;
        Err(self.fail(EXCEPTION, abi::THROWN_VALUE))
    }

    /// Text can live in a word without a heap box. Keep charging its storage
    /// until an actual collection, even when rechecking the boxed buffers.
    pub(super) fn pace(&self, bytes: usize) {
        self.charge_storage(bytes, false);
    }

    /// Bytes in live boxes, including cycles. The heap walk skips spare
    /// slots whose strong count is zero. Defer to the normal collection
    /// path if a payload is still being edited.
    #[inline(never)]
    fn boxed_bytes(&self) -> Option<usize> {
        let mut live = Some(0usize);
        self.heap.for_each_live_gc(|object| {
            if let Some(total) = live {
                live = object.try_borrow().ok().map(|p| total.saturating_add(weight(&p.kind)));
            }
        });
        live
    }

    /// Collect on doubling the previous live storage, with a minimum
    /// interval of a quarter of the slab budget. A large temporary buffer
    /// can already have been freed by its last owner before the next charge.
    fn charge_storage(&self, bytes: usize, boxed: bool) {
        if bytes == 0 { return; }
        let floor = (self.limits.1 / 4).max(4096);
        let (estimate, trigger) = self.pace.get();
        let trigger = if trigger == 0 { floor } else { trigger };
        let total = estimate.saturating_add(bytes);
        let incoming = if boxed { bytes } else { 0 };
        #[cfg(feature = "aot-buffer")]
        let total = if let Some(state) = self.dynamic.get() {
            let buffered = state.buffered.get();
            // Return the charges of large buffers dropped since the last
            // measurement. The text part of the estimate is independent.
            let freed = if total >= trigger && estimate != usize::MAX {
                state.released.take().min(buffered)
            } else { 0 };
            let total = estimate.saturating_sub(freed).saturating_add(bytes);
            state.buffered.set((buffered - freed).saturating_add(incoming));
            // Only a release of boxed storage can lower the estimate.
            // Count the incoming request once, even before its box exists.
            let other = estimate.saturating_sub(buffered).saturating_add(bytes);
            if total >= trigger && estimate != usize::MAX && buffered > freed && other < trigger {
                if let Some(live) = self.boxed_bytes() {
                    let actual = other.saturating_add(live);
                    if actual < trigger {
                        state.released.recounted();
                        state.buffered.set(live.saturating_add(incoming));
                        self.pace.set((actual, trigger));
                        return;
                    }
                }
            }
            total
        } else { total };
        if total < trigger || !self.collect_for_allocation(false) {
            self.pace.set((total, trigger));
            return;
        }
        // The pending box cannot have been collected. Include it in the
        // baseline so that its view does not immediately trigger another trial.
        let live = self.boxed_bytes().unwrap_or(0);
        let retained = live.saturating_add(incoming);
        #[cfg(feature = "aot-buffer")]
        if let Some(state) = self.dynamic.get() {
            state.released.recounted();
            state.buffered.set(retained);
        }
        self.pace.set((live.saturating_add(bytes), retained.saturating_add(retained.max(floor))));
    }
    /// What is remembered about a text that is a name of the program, with its index.
    #[inline]
    pub(super) fn name_hint(&self, name: &Value) -> Option<(u32, &NameHint)> {
        let n = name.0.aux >> abi::TEXT_NAME_SHIFT;
        if !matches!(name.0.tag, abi::TEXT | abi::SHORT) || n == 0 { return None; }
        let (index, state) = (n - 1, self.state());
        let module = &state.module;
        let (constant, hint) = match module.constants.get(index as usize) {
            Some(constant) => (constant, module.hints.get(index as usize)?),
            None => state.made_names.get(index).map(|(name, hint)| (name, hint))?,
        };
        constant.same(name).then_some((index, hint))
    }
    /// The constant of the program that spells `key`, of hash `hash`, for a text that was made as it ran.
    pub(super) fn program_name(&self, key: &Value, hash: u64) -> Option<Value> {
        let state = self.state();
        let names = state.names.get_or_init(|| {
            let mut all: Vec<_> = state.module.constants.iter().enumerate()
                .filter_map(|(i, c)| Some((self.name_hint(c)?.1.hash, i as u32))).collect();
            all.sort_unstable();
            all
        });
        names[names.partition_point(|n| n.0 < hash)..].iter().take_while(|n| n.0 == hash)
            .map(|n| &state.module.constants[n.1 as usize]).find(|name| self.identical(name, key)).cloned()
    }
    /// The name of the program that spells `key`, of hash `hash`. A text that is none yet becomes one while there is
    /// room for more, when it is short and says nothing about its place among other names.
    pub(super) fn name_for(&self, key: &Value, hash: u64) -> Option<Value> {
        if let Some(name) = self.program_name(key, hash) { return Some(name); }
        let made = &self.state().made_names;
        if let Some(name) = made.find(self, key, hash) { return Some(name); }
        if !made.takes(key) || !table::ordinary_name(key) { return None; }
        made.add(if key.tag() == abi::SHORT { key.clone() } else { text::apart(self, key)? }, hash)
    }

    /// The name that [`Context::keep_read_name`] kept for the text `text`.
    #[cfg(feature = "aot-json")]
    pub(super) fn read_name(&self, text: &str) -> Option<&Value> {
        let index = self.state().read_names.place(text.as_bytes()).get().checked_sub(1)?;
        Some(self.constant(index)).filter(|name| name.spells(text.as_bytes()))
    }
    /// Have the next text with the bytes of `name`, which is no symbol, find that name.
    pub(super) fn keep_read_name(&self, name: &Value) {
        let Some((index, _)) = self.name_hint(name) else { return };
        let keep = |bytes: &[u8]| self.state().read_names.place(bytes).set(index + 1);
        match Short::of(name.word()) {
            Some(s) => keep(s.bytes()),
            None => { name.with_text(|t| if !t.symbol { keep(t.bytes()) }); }
        }
    }
    /// The name of the program that spells the text `key`, which is none itself, as [`Context::name_for`] has it.
    pub(super) fn name_of_text(&self, key: &Value) -> Option<Value> {
        let kept = |bytes: &[u8]| Some(self.constant(self.state().read_names.place(bytes).get().checked_sub(1)?));
        let found = match Short::of(key.word()) {
            Some(s) => kept(s.bytes()).filter(|name| name.same(key)),
            None => key.with_text(|t| if t.symbol || !t.buffer.try_flatten() { None } else { kept(t.bytes()) }).flatten()
                .filter(|name| name.tag() == abi::TEXT && self.identical(name, key)),
        };
        if let Some(name) = found { return Some(name.clone()); }
        let name = self.name_for(key, self.text_hash(key))?;
        self.keep_read_name(&name);
        Some(name)
    }

    /// Whether [`Context::name_for`] has a name for `key`.
    pub(super) fn has_name_for(&self, key: &Value, hash: u64) -> bool {
        let made = &self.state().made_names;
        made.takes(key) && table::ordinary_name(key) || self.program_name(key, hash).is_some() || made.find(self, key, hash).is_some()
    }
    pub(super) fn object(&self, object: Object) -> Res<Value> {
        let kind = Kind::Dynamic(object);
        #[cfg(feature = "aot-buffer")]
        let kind = {
            let bytes = weight(&kind);
            let mut kind = kind;
            if bytes != 0 {
                self.charge_storage(bytes, true);
                if let (Kind::Dynamic(object), Some(state)) = (&mut kind, self.dynamic.get()) {
                    object.track(bytes, &state.released);
                }
            }
            kind
        };
        let root = self.allocate(0, 0, self.dynamic_slab)?;
        {
            let mut payload = root.borrow_mut();
            payload.kind = kind;
            payload.view = match &mut payload.kind {
                Kind::Dynamic(Object::Table(t)) => t.expose(),
                #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
                Kind::Dynamic(Object::Typed(t)) => t.expose(),
                Kind::Dynamic(Object::Cell(v)) => core::ptr::from_mut(v) as usize as u64 | 1,
                _ => no_view(),
            };
        }
        Ok(Value::object(root))
    }
    pub(super) fn new_list(&self, kind: u32, items: Vec<Value>) -> Res<Value> {
        self.new_table(Table::from_items(kind, items))
    }
    pub(super) fn boxed<T>(&self, value: T) -> Res<Box<T>> {
        // The fallible box constructor consumes its input even on failure. Reserve
        // uninitialized storage first so a retry still has the original value.
        #[cfg(all(feature = "gc-fallible-init", not(feature = "hosted")))]
        return self.try_storage(|| Box::<T>::try_new_uninit().ok()).map(|slot| Box::write(slot, value));
        #[cfg(not(all(feature = "gc-fallible-init", not(feature = "hosted"))))]
        Ok(Box::new(value))
    }
    /// Append with a fallible reservation.
    #[inline]
    pub(super) fn push<T>(&self, to: &mut Vec<T>, value: T) -> Res<()> {
        library::reserve(self, to, 1)?;
        to.push(value);
        Ok(())
    }
    /// Write text to a channel of the host's sink.
    pub(super) fn write(&self, channel: u32, bytes: &[u8]) {
        if let Some(out) = self.output.get() {
            let bytes = text::outside(self.rules().units(), bytes);
            // SAFETY: the host's sink reads the fragment during the call.
            unsafe { out(channel, bytes.as_ptr(), bytes.len() as u32) }
        }
    }
}

/// The registers of the running activation.
#[derive(Clone, Copy)]
pub struct Regs(*mut Value);

impl Regs {
    /// # Safety
    /// `base` is the base a compiled body received or passed to a service.
    pub unsafe fn new(base: *mut Word) -> Self { Self(base.cast()) }
    pub fn get(&self, r: u32) -> Value {
        // SAFETY: the compiler only names registers of the activation, and
        // no reference into the stack is ever kept.
        unsafe { (*self.0.add(r as usize)).clone() }
    }
    pub fn word(&self, r: u32) -> Word {
        // SAFETY: as above.
        unsafe { (*self.0.add(r as usize)).word() }
    }
    /// Look at a register in place. `f` must not run compiled code or store to a register.
    #[inline]
    pub(super) fn peek<T>(&self, r: u32, f: impl FnOnce(&Value) -> T) -> T {
        // SAFETY: as above, and nothing writes the register while `f` runs.
        f(unsafe { &*self.0.add(r as usize) })
    }
    /// Store and release the previous value last, outside any borrow.
    pub fn set(&self, r: u32, value: Value) {
        // SAFETY: as above. The old value drops after the slot is valid.
        drop(unsafe { core::ptr::replace(self.0.add(r as usize), value) });
    }
    pub fn take(&self, r: u32) -> Value {
        // SAFETY: as above.
        unsafe { core::ptr::replace(self.0.add(r as usize), Value::NIL) }
    }
    pub fn list(&self, ctx: &Context, first: u32, count: u32) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        library::reserve(ctx, &mut out, count as usize)?;
        out.extend((first..first + count).map(|r| self.get(r)));
        Ok(out)
    }
}

/// Define services. The body is a `Res<()>` expression over a context
/// reference, the registers and the four operands.
macro_rules! service {
    ($( $(#[$m:meta])* fn $name:ident($ctx:ident, $r:ident, $a:ident, $b:ident, $c:ident, $imm:ident) $body:block )+) => {
        $(
            $(#[$m])*
            /// # Safety
            /// Called by compiled code under the module contract.
            #[no_mangle]
            pub unsafe extern "C" fn $name(
                raw: *mut $crate::managed::Context, base: *mut $crate::managed::dynamic::Word,
                $a: u32, $b: u32, $c: u32, $imm: u32,
            ) -> u32 {
                let Some($ctx) = raw.as_ref() else { return $crate::aot_abi::INVALID };
                let $r = $crate::managed::dynamic::Regs::new(base);
                let _ = (&$r, $a, $b, $c, $imm);
                let run = || -> $crate::managed::dynamic::Res<()> { $body };
                match run() { Ok(()) => $crate::aot_abi::OK, Err(status) => status }
            }
        )+
    };
}
pub(super) use service;

// Operations shared between the files of this module, by owner:
//
// call.rs
//   Context::call_value(&self, f: &Value, args: Vec<Value>) -> Res<Value>          first result
//   Context::call_values(&self, f: &Value, args: Vec<Value>) -> Res<Vec<Value>>    all results
//   Context::call_keywords(&self, f: &Value, args: Vec<Value>, named: &Value) -> Res<Value>
//   Context::call_hook(&self, on: &Value, hook: Hook, args: Vec<Value>) -> Res<Option<Value>>
//   Context::construct_value(&self, class: &Value, args: Vec<Value>) -> Res<Value>
//   Context::enter(&self, function: Value, args: Vec<Value>) -> Res<()>            results in the pack
//   Context::caught(&self) -> Res<Value>                                           take the pending exception
//   Context::is_callable(&self, v: &Value) -> bool
// arith.rs
//   Context::truthy(&self, v: &Value) -> Res<bool>
//   Context::equal(&self, a: &Value, b: &Value) -> Res<bool>                       language equality
//   Context::identical(&self, a: &Value, b: &Value) -> bool                        key equality, no hooks
//   Context::compare(&self, op: u32, a: &Value, b: &Value) -> Res<bool>
//   Context::arith(&self, op: u32, a: &Value, b: &Value) -> Res<Value>
//   Context::to_num(&self, v: &Value) -> Res<f64>
//   Context::to_int(&self, v: &Value) -> Res<i64>
//   Context::hash(&self, v: &Value) -> Res<u64>                                    consistent with identical
// table.rs
//   Context::get(&self, on: &Value, key: &Value) -> Res<Value>                     full index semantics
//   Context::set(&self, on: &Value, key: Value, value: Value) -> Res<()>
//   Context::field(&self, on: &Value, name: &Value) -> Res<Value>
//   Context::set_field(&self, on: &Value, name: &Value, value: Value) -> Res<()>
//   Context::lookup(&self, on: &Value, name: &Value) -> Res<Option<Value>>         field without a missing error
//   Context::raw_get(&self, on: &Value, key: &Value) -> Res<Option<Value>>
//   Context::raw_set(&self, on: &Value, key: Value, value: Value) -> Res<()>
//   Context::remove(&self, on: &Value, key: &Value) -> Res<Option<Value>>
//   Context::contains(&self, on: &Value, key: &Value) -> Res<bool>
//   Context::hook(&self, on: &Value, hook: Hook) -> Option<Value>                  unbound hook function
//   Context::iterate(&self, v: &Value, mode: u32) -> Res<Value>                    iterator of `Iterate`
//   Context::advance(&self, iterator: &Value) -> Res<Option<Value>>
//   Context::collect(&self, v: &Value) -> Res<Vec<Value>>                          every value of an iterable
//   Context::instance_of(&self, v: &Value, class: &Value) -> Res<bool>
//   Context::length(&self, v: &Value) -> Res<usize>
//   receiver_kind(v: &Value) -> Option<u8>                                         `ON_*` of a value
// text.rs
//   Context::text(&self, v: &Value) -> Option<Text>  (as `text_of`)                cheap clone of the buffer
//   Context::new_text(&self, s: &str) -> Res<Value>                                in the module's unit mode
//   Context::new_bytes(&self, b: &[u8]) -> Res<Value>
//   Context::new_spelled(&self, s: &str) -> Res<Value>                           characters already in the module's spelling
//   Context::display(&self, v: &Value, quoted: bool) -> Res<alloc::string::String>
//   Context::text_units(&self, v: &Value) -> usize
//   Context::text_at(&self, v: &Value, unit: usize) -> Res<Value>                  one-unit text
//   Context::concat(&self, parts: &[Value]) -> Res<Value>
//   Context::text_slice(&self, v: &Value, from: usize, to: usize) -> Res<Value>
// number.rs
//   format_number(n: f64, format: abi::NumberFormat) -> alloc::string::String
//   parse_number(s: &str) -> Option<f64>
// library.rs
//   Context::intrinsic(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value>       extra results go to the pack
// fiber.rs
//   Context::new_fiber(&self, function: Value, args: Vec<Value>, flags: u32) -> Res<Value>
//   Context::resume_fiber(&self, fiber: &Value, op: u32, values: Vec<Value>) -> Res<Resumption>
//   Context::fiber_intrinsic(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value>
//   Context::advance_fiber(&self, fiber: &Value) -> Res<Option<Value>>             next of a generator, extra values to the pack
//   Context::native_boundary(&self) -> Boundary                                    guard: no suspension across a native frame
//   fiber_receiver(v: &Value) -> Option<u8>                                        ON_PROMISE or ON_FIBER of a fiber value
//   run_jobs(raw: *mut Context, limit: u32, ran: *mut u32) -> u32                  image.rs forwards lumen_v1_run_jobs

/// The bytes a value owns outside the slab.
fn weight(kind: &Kind) -> usize {
    match kind {
        Kind::Text(t) => t.cost(),
        #[cfg(feature = "aot-buffer")]
        Kind::Dynamic(Object::Frozen(b)) => b.len(),
        #[cfg(feature = "aot-buffer")]
        kind => kind.bytes().map_or(0, |b| b.len()),
        #[cfg(not(feature = "aot-buffer"))]
        _ => 0,
    }
}
