//! Tables of the dynamic tier: lists, tuples, maps, sets, objects, classes and
//! value types behind one payload. The rules in [`crate::aot_abi::dynamic`]
//! decide how keys, fields and positions behave.
use super::*;
use crate::aot_abi::{position, FROM_END, ONE_BASED};
use crate::table::{Entry, OrderedMap};
use alloc::rc::Rc;
pub use items::Items;

mod access;
mod cursor;
mod items;
mod keys;
mod proto;
mod sequence;
mod services;

pub use cursor::Cursor;
pub use services::*;
pub(in crate::managed::dynamic) use proto::GUARD_CALL;

/// A stored property: a plain value, or a getter and setter pair.
#[derive(Clone, Debug)]
pub enum Prop {
    Plain(Value),
    Getset(Box<Getset>),
}

#[derive(Clone, Debug)]
pub struct Getset {
    pub get: Value,
    pub set: Value,
}

impl Prop {
    fn edges(&self) -> impl Iterator<Item = &Value> {
        let (first, second) = match self {
            Self::Plain(v) => (v, None),
            Self::Getset(g) => (&g.get, Some(&g.set)),
        };
        core::iter::once(first).chain(second)
    }
}

/// Weak parts of a table.
pub const WEAK_KEYS: u8 = 1;
pub const WEAK_VALUES: u8 = 2;

pub struct Table {
    pub kind: u32,
    /// Elements of lists, tuples and value types, and the dense array part of
    /// a map whose keys count from one.
    pub items: Items,
    map: Entries,
    /// The prototype of an object, the first base of a class, or the
    /// metatable of a map.
    pub proto: Value,
    /// The name of a class.
    pub name: Value,
    /// The ancestors of a class in resolution order, without the class itself.
    pub linear: Vec<Value>,
    pub weak: u8,
    /// An object that is only an identity and a prototype, named apart in the kind names.
    pub opaque: bool,
    /// A map whose length is the number of elements of its array part, as the program's rules say.
    pub(super) counted: bool,
    /// A map whose array part grows by one more element at its end with no hook in the way, as the
    /// program's rules say: compiled code may append in place.
    pub(super) appends: bool,
    /// The table of the globals: every change to it counts in [`writes`], and compiled code
    /// stores in none of its fields.
    pub(super) scope: bool,
    /// How [`Table::expose`] described the elements last, as `VIEW_` bits, for
    /// [`Table::expose_items`].
    view: u8,
    /// For a class: the table whose roles apply to the class itself, or NIL.
    pub meta: Value,
    /// Bits the program sets on a table: [`CLOSED`] and [`HAS_MEMBERS`].
    pub flags: u8,
    /// The guard bits of the roles this table holds as a prototype, and the epoch they were read at.
    pub guard: (u32, u8),
    /// The hooks, one bit each, this table was found not to hold as own fields since it last changed.
    pub absent: core::cell::Cell<u64>,
    /// A list of the callables that hash and compare the keys, or NIL for the default rules.
    pub keys: Value,
    /// The type codes a program labelled the keys and the values with. A labelled list or map keeps the class of its elements in `name`.
    pub labels: (u32, u32),
    /// The stored keys of properties that enumeration skips.
    hidden: Vec<Value>,
    /// The fixed fields of an instance of a class with a layout. On such a class it only holds the shape its instances get.
    fixed: Option<Fixed>,
    direct: abi::Direct,
}

/// The entries of a table past its fields of a shape, apart until the first is added: most
/// tables of a shape never have one.
#[derive(Clone, Default)]
struct Entries(Option<alloc::boxed::Box<OrderedMap<Value, Prop>>>);

impl Entries {
    fn is_empty(&self) -> bool { self.0.as_ref().is_none_or(|m| m.is_empty()) }
    fn len(&self) -> usize { self.0.as_ref().map_or(0, |m| m.len()) }
    fn slots(&self) -> usize { self.0.as_ref().map_or(0, |m| m.slots()) }
    fn get(&self, pos: usize) -> Option<&Entry<Value, Prop>> { self.0.as_ref()?.get(pos) }
    fn key_at(&self, pos: usize) -> Option<&Value> { self.0.as_ref()?.key_at(pos) }
    fn key_mut(&mut self, pos: usize) -> Option<&mut Value> { self.0.as_mut()?.key_mut(pos) }
    fn val_mut(&mut self, pos: usize) -> Option<&mut Prop> { self.0.as_mut()?.val_mut(pos) }
    fn iter(&self) -> impl DoubleEndedIterator<Item = &Entry<Value, Prop>> { self.0.iter().flat_map(|m| m.iter()) }
    fn iter_pos(&self) -> impl DoubleEndedIterator<Item = (usize, &Entry<Value, Prop>)> { self.0.iter().flat_map(|m| m.iter_pos()) }
    fn find(&self, hash: u64, matches: impl FnMut(&Value) -> bool) -> Option<usize> { self.0.as_ref()?.find(hash, matches) }
    fn find_remove(&mut self, hash: u64, matches: impl FnMut(&Value) -> bool) -> Option<Entry<Value, Prop>> { self.0.as_mut()?.find_remove(hash, matches) }
    fn remove(&mut self, pos: usize) -> Option<Entry<Value, Prop>> { self.0.as_mut()?.remove(pos) }
    fn cursor_after(&self, pos: usize) -> u64 { self.0.as_ref().map_or(pos as u64 + 1, |m| m.cursor_after(pos)) }
    fn next_from_cursor(&self, cursor: &mut u64) -> Option<(usize, &Entry<Value, Prop>)> { self.0.as_ref()?.next_from_cursor(cursor) }
    fn insert_new(&mut self, hash: u64, key: Value, val: Prop) -> usize { self.map().insert_new(hash, key, val) }
    fn set_reuse(&mut self, on: bool) { self.map().set_reuse(on) }
    fn try_reserve(&mut self, additional: usize) -> bool {
        if additional == 0 && self.0.is_none() { return true; }
        self.map().try_reserve(additional)
    }
    fn map(&mut self) -> &mut OrderedMap<Value, Prop> { self.0.get_or_insert_with(|| alloc::boxed::Box::new(OrderedMap::new())) }
}

/// The names of the fixed fields of a table, in slot order. A class with a layout shares one with its
/// instances. Maps and objects grow theirs a name at a time from the root of their kind, so tables
/// that got the same names in the same order share a shape. The names are owned values, so they stay
/// alive as long as the shape does.
pub(super) struct Shape {
    pub(super) names: Box<[Value]>,
    /// For a shape that grows: the hash of every name, and the kind of the tables that have it.
    grown: Option<(Box<[u64]>, u32)>,
    /// The shapes one more name leads to.
    next: core::cell::RefCell<Vec<Rc<Shape>>>,
    /// A layout the program keeps until it ends, as it keeps every grown shape.
    kept: bool,
}

/// The most names a shape grows to. A table with more keeps its fields in the hashed part.
const MAX_GROWN: usize = 32;
/// The most shapes one shape leads to.
const MAX_NEXT: usize = 32;

impl Shape {
    /// The fields of a class with a layout.
    pub(super) fn layout(names: Box<[Value]>, kept: bool) -> Self {
        Self { names, grown: None, next: core::cell::RefCell::new(Vec::new()), kept }
    }

    /// The shape without names that the tables of `kind` grow from.
    pub(super) fn root(kind: u32) -> Rc<Self> {
        Rc::new(Self { names: Box::default(), grown: Some((Box::default(), kind)), next: core::cell::RefCell::new(Vec::new()), kept: true })
    }

    fn grows(&self) -> bool { self.grown.is_some() }

    /// Whether no other shape can have this one's address while the program runs, so the address
    /// names it to compiled code.
    fn lasting(&self) -> bool { self.kept }

    /// The shape with `key`, of hash `hash`, after these names. None when it may not grow.
    fn with(self: &Rc<Self>, key: &Value, hash: u64) -> Option<Rc<Self>> {
        let (hashes, kind) = self.grown.as_ref()?;
        if let Some(found) = self.next.borrow().iter().find(|s| s.names.last().is_some_and(|n| n.same(key))) {
            return Some(found.clone());
        }
        let count = self.names.len();
        if count >= MAX_GROWN || self.next.borrow().len() >= MAX_NEXT { return None; }
        let (mut names, mut more) = (Vec::new(), Vec::new());
        if names.try_reserve_exact(count + 1).is_err() || more.try_reserve_exact(count + 1).is_err() { return None; }
        names.extend(self.names.iter().cloned());
        names.push(key.clone());
        more.extend_from_slice(hashes);
        more.push(hash);
        let shape = Rc::new(Self {
            names: names.into_boxed_slice(), grown: Some((more.into_boxed_slice(), *kind)), next: core::cell::RefCell::new(Vec::new()),
            kept: true,
        });
        if self.next.borrow_mut().try_reserve(1).is_err() { return None; }
        self.next.borrow_mut().push(shape.clone());
        Some(shape)
    }
}

/// The fixed part of a table: a slot for every name of the shape. A slot of a layout is HOLE until
/// the field is set, and a name is either in its slot or, with a getter and setter, in the hashed
/// part. A grown shape has no hashed part beside it and no HOLE in its slots.
#[derive(Clone)]
pub(super) struct Fixed {
    shape: Rc<Shape>,
    slots: Vec<Value>,
}

impl Fixed {
    /// The slots of a table that grows its fields from `root`, with room for `room` of them.
    pub(super) fn grown(root: &Rc<Shape>, room: usize) -> Option<Self> {
        let mut slots = Vec::new();
        slots.try_reserve_exact(room).ok()?;
        Some(Self { shape: root.clone(), slots })
    }

    /// A slot for every name of `shape`, holding `slots`.
    pub(super) fn filled(shape: Rc<Shape>, slots: Vec<Value>) -> Self {
        debug_assert_eq!(shape.names.len(), slots.len());
        Self { shape, slots }
    }
}

/// A table that refuses new fields. On a class, its instances are born with it.
pub const CLOSED: u8 = 1;
/// A class holds a member with the roles `MemberWrite` or `MemberErase`.
pub const HAS_MEMBERS: u8 = 2;
/// A class that may not be instantiated: its refusal message is stored under the key `\0refusal`.
pub const REFUSES: u8 = 4;
/// An object or class that stands for a value held under the key named by `NAME_BOXED`.
pub const BOXED: u8 = 8;
/// A table whose entries cannot be removed.
pub const SEALED: u8 = 16;
/// A table whose entries cannot be changed. Frozen is this with `CLOSED` and `SEALED`.
pub const READONLY: u8 = 32;
/// A table a cached method lookup went through: every change to it counts in [`changes`].
pub const WATCHED: u8 = 64;
/// A member that stands for the receiver's own entry under the name it is found by: reading,
/// writing and erasing it are those of that entry, so it changes nothing about field access.
pub const OWN_MEMBER: u8 = 128;

static CHANGES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// How often a watched table changed, or `u32::MAX` once that many changes stopped the caches.
pub(super) fn changes() -> u32 { CHANGES.load(core::sync::atomic::Ordering::Relaxed) }

/// Where compiled code reads [`changes`].
pub(super) fn changes_address() -> u64 { CHANGES.as_ptr() as usize as u64 }

pub(super) fn changed() {
    let n = changes();
    if n != u32::MAX { CHANGES.store(n + 1, core::sync::atomic::Ordering::Relaxed); }
}

static WRITES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// How often the globals changed. It stops at `u32::MAX - 1`, and no global read is kept then.
pub(super) fn writes() -> u32 { WRITES.load(core::sync::atomic::Ordering::Relaxed) }

/// Where compiled code reads [`writes`].
pub(super) fn writes_address() -> u64 { WRITES.as_ptr() as usize as u64 }

pub(super) fn wrote() {
    let n = writes();
    if n < u32::MAX - 1 { WRITES.store(n + 1, core::sync::atomic::Ordering::Relaxed); }
}

/// How [`abi::Direct::proto`] names the prototype `proto` of a table.
pub(super) fn proto_key(proto: &Value) -> u64 {
    proto.handle().map_or(1, |h| h as usize as u64)
}

/// The elements are readable to compiled code.
const VIEW_PLAIN: u8 = 1;
/// And replaceable.
const VIEW_WRITES: u8 = 2;
/// Their count is the length.
const VIEW_COUNTS: u8 = 4;
/// Compiled code may append one (see [`abi::Direct::room`]).
const VIEW_APPENDS: u8 = 8;
/// The view points at the slots of the fields instead.
const VIEW_SLOTS: u8 = 16;

/// An allocation was refused.
pub(super) struct Full;

/// What happened to a value stored in the sequence part of a table.
pub(super) enum Placed {
    /// Stored. The value it replaced is dropped by the caller outside the borrow.
    Done(Value),
    /// The key belongs to the hashed part.
    Elsewhere(Value),
    /// The position lies past the end of a list that may not grow.
    Bounds(Value),
    Full,
}

/// What happened to a value stored in the hashed part.
pub(super) enum Old {
    Nothing,
    Prop(Prop),
    Entry(crate::table::Entry<Value, Prop>),
    Full,
}

/// Largest gap a sparse write fills with holes.
const MAX_GAP: usize = 1 << 24;

impl Table {
    pub fn new(kind: u32) -> Self {
        Self {
            kind, items: Items::new(), map: Entries::default(), proto: Value::NIL, name: Value::NIL,
            linear: Vec::new(), weak: 0, opaque: false, counted: false, appends: false, scope: false, view: 0, meta: Value::NIL, flags: 0, guard: (0, 0), absent: core::cell::Cell::new(0), keys: Value::NIL, labels: (0, 0), hidden: Vec::new(), fixed: None, direct: abi::Direct::default(),
        }
    }

    /// Describe the elements to compiled code, after any change. Returns the address.
    #[inline]
    pub(super) fn expose(&mut self) -> u64 {
        let listed = matches!(self.kind, abi::LIST | abi::TUPLE);
        // The elements of a value type are positional, as those of a tuple.
        let plain = (listed || matches!(self.kind, abi::MAP | abi::VALUE)) && self.proto.is_nil() && self.linear.is_empty();
        let counts = plain && !self.opaque && (listed || self.counted && self.kind == abi::MAP);
        let n = if plain { u32::try_from(self.items.len()).map_or(0, |n| n.min(u32::MAX - 1)) } else { 0 };
        let (slots, fields) = match &self.fixed {
            Some(f) if self.items.is_empty() && !f.shape.grows() => ((f.slots.as_ptr() as usize as u64, u16::try_from(f.slots.len()).unwrap_or(0)), true),
            _ => ((self.items.as_mut_ptr() as usize as u64, 0), false),
        };
        let shaped = match &self.fixed {
            Some(f) if f.shape.lasting() && f.slots.len() == f.shape.names.len() => (Rc::as_ptr(&f.shape) as usize as u64, f.slots.as_ptr() as usize as u64),
            _ => (0, 0),
        };
        let alone = shaped.0 != 0 && self.map.is_empty() && self.hidden.is_empty() && self.linear.is_empty();
        let library = !fielded(self.kind) && self.fixed.is_none() && self.proto.is_nil() && self.hidden.is_empty() && self.linear.is_empty();
        let appends = self.appends && counts && self.map.is_empty() && self.fixed.is_none() && self.hidden.is_empty()
            && self.weak == 0 && self.keys.is_nil() && self.flags & WATCHED == 0 && !self.frozen();
        // A field of a value type may keep its kind of number when stored, which only the runtime does.
        let writes = !matches!(self.kind, abi::TUPLE | abi::VALUE) && !self.frozen();
        self.view = [(plain, VIEW_PLAIN), (writes, VIEW_WRITES), (counts, VIEW_COUNTS), (appends, VIEW_APPENDS), (fields, VIEW_SLOTS)]
            .iter().fold(0, |bits, &(on, bit)| if on { bits | bit } else { bits });
        self.direct = abi::Direct {
            data: slots.0,
            readable: n,
            writable: if writes { n } else { 0 },
            count: if counts { n + 1 } else { 0 },
            room: if appends { u32::try_from(self.items.capacity()).map_or(u32::MAX - 1, |c| c.min(u32::MAX - 1)) } else { 0 },
            length: if appends { self.items.length_address() } else { 0 },
            fields: slots.1,
            stores: if self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.scope { slots.1 } else { 0 },
            shape: if library { self.library_shape() } else { shaped.0 },
            slots: shaped.1,
            writes: if self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.scope { shaped.1 } else { 0 },
            proto: if alone { proto_key(&self.proto) } else if library { proto_key(&Value::NIL) } else { 0 },
        };
        core::ptr::from_ref(&self.direct) as usize as u64
    }

    /// Describe the fields of an object to compiled code after one more name was added to the shape
    /// it grows: nothing else of what [`Table::expose`] found changed.
    pub(super) fn expose_fields(&mut self) {
        let grown = match &self.fixed {
            Some(f) if self.kind == abi::OBJECT && f.shape.lasting() && f.slots.len() == f.shape.names.len() => {
                Some((Rc::as_ptr(&f.shape) as usize as u64, f.slots.as_ptr() as usize as u64))
            }
            _ => None,
        };
        let Some((shape, slots)) = grown else { self.expose(); return };
        let alone = self.map.is_empty() && self.hidden.is_empty() && self.linear.is_empty();
        let open = self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.scope;
        let proto = if alone { proto_key(&self.proto) } else { 0 };
        let d = &mut self.direct;
        d.shape = shape;
        d.slots = slots;
        d.writes = if open { slots } else { 0 };
        d.proto = proto;
    }

    /// Describe the elements to compiled code after a change to them alone: what decides how they
    /// are described stays as [`Table::expose`] found it.
    pub(super) fn expose_items(&mut self) {
        if self.view & VIEW_SLOTS != 0 {
            self.expose();
            return;
        }
        let n = if self.view & VIEW_PLAIN != 0 { u32::try_from(self.items.len()).map_or(0, |n| n.min(u32::MAX - 1)) } else { 0 };
        let room = u32::try_from(self.items.capacity()).map_or(u32::MAX - 1, |c| c.min(u32::MAX - 1));
        let d = &mut self.direct;
        d.data = self.items.as_mut_ptr() as usize as u64;
        d.readable = n;
        d.writable = if self.view & VIEW_WRITES != 0 { n } else { 0 };
        d.count = if self.view & VIEW_COUNTS != 0 { n + 1 } else { 0 };
        d.room = if self.view & VIEW_APPENDS != 0 { room } else { 0 };
    }

    /// The layout the instances of this class get, or the layout of this instance.
    pub(super) fn shape(&self) -> Option<&Rc<Shape>> { self.fixed.as_ref().filter(|f| !f.shape.grows()).map(|f| &f.shape) }

    /// The layout of this table when it is an instance with its slots.
    pub(super) fn instance_shape(&self) -> Option<&Rc<Shape>> {
        self.fixed.as_ref().filter(|f| self.kind != abi::CLASS && !f.shape.grows() && f.slots.len() == f.shape.names.len()).map(|f| &f.shape)
    }

    /// The shape the field at `pos` has its slot in, as compiled code sees it in [`abi::Direct`].
    pub(super) fn shape_at(&self, pos: usize) -> Option<u64> {
        let f = self.fixed.as_ref().filter(|f| f.shape.lasting() && pos < f.slots.len() && f.slots.len() == f.shape.names.len())?;
        Some(Rc::as_ptr(&f.shape) as usize as u64)
    }

    /// Whether no key but the positions of the elements finds an entry of this table.
    pub(super) fn keyless(&self) -> bool { self.map.is_empty() && self.fixed.is_none() }

    /// Whether this table keeps its fields in slots of a shape it grows.
    fn grown(&self) -> bool { self.fixed.as_ref().is_some_and(|f| f.shape.grows()) }

    /// Whether the shape compiled code sees names every own field of this table.
    pub(super) fn shaped_alone(&self) -> bool { self.direct.proto != 0 }

    /// The shape compiled code sees for a container that inherits nothing and has no fields but
    /// perhaps keyed entries: every such container of the same kind, frozen or not, finds the
    /// methods of the library. Odd, so it is no address and names no slots.
    fn library_shape(&self) -> u64 {
        1 | u64::from(self.map.is_empty()) << 1 | u64::from(self.frozen()) << 2 | u64::from(self.kind) << 3
    }

    /// Store the new plain field `key`, a name of the program of hash `hash`, in one more slot, when
    /// this table grows its shape and may. Gives the value back otherwise.
    pub(super) fn grow(&mut self, key: &Value, hash: u64, value: Value) -> Result<(), Value> {
        let fits = self.map.is_empty() && self.hidden.is_empty() && self.weak == 0 && self.keys.is_nil()
            && value.tag() != abi::HOLE && key.is_text();
        let Some(f) = self.fixed.as_mut().filter(|f| fits && f.shape.grown.as_ref().is_some_and(|g| g.1 == self.kind)) else { return Err(value) };
        let Some(next) = f.shape.with(key, hash) else { return Err(value) };
        if f.slots.try_reserve(1).is_err() { return Err(value); }
        f.slots.push(value);
        f.shape = next;
        Ok(())
    }

    /// Move the fields of a grown shape to the hashed part, in slot order, which keeps the positions
    /// and cursors of every entry. False when memory ran out.
    pub(super) fn dictionary(&mut self) -> bool {
        if !self.grown() { return true; }
        let count = self.count();
        if !self.map.try_reserve(count) { return false; }
        let Some(f) = self.fixed.take() else { return true };
        let hashes = f.shape.grown.as_ref().map(|g| &g.0[..]).unwrap_or_default();
        for ((name, value), hash) in f.shape.names.iter().zip(f.slots).zip(hashes) {
            self.map.insert_new(*hash, name.clone(), Prop::Plain(value));
        }
        true
    }

    /// Make the keys or values of this table weak, or neither. False when memory ran out.
    pub(super) fn set_weak(&mut self, bits: u8) -> bool {
        if bits != 0 && !self.dictionary() { return false; }
        self.weak = bits;
        true
    }

    /// Replace the fixed part: a class with a shape and no slots, or an instance with its slots.
    pub(super) fn use_fixed(&mut self, fixed: Fixed) { self.fixed = Some(fixed); }

    /// The address of a lasting shape, its names and the slots holding them, when every name of the
    /// shape has its slot: every table of that shape holds those fields in the same slots.
    pub(super) fn fixed_fields(&self) -> Option<(u64, &[Value], &[Value])> {
        let f = self.fixed.as_ref().filter(|f| f.shape.lasting() && f.slots.len() == f.shape.names.len())?;
        Some((Rc::as_ptr(&f.shape) as usize as u64, &f.shape.names, &f.slots))
    }

    fn count(&self) -> usize { self.fixed.as_ref().map_or(0, |f| f.slots.len()) }

    /// Whether `hash` may be the hash of the name of slot `i`.
    fn may_be(f: &Fixed, i: usize, hash: u64) -> bool {
        f.shape.grown.as_ref().is_none_or(|g| g.0.get(i) == Some(&hash))
    }

    /// The value in a slot, when it is set and belongs to the field `name`.
    pub(super) fn slot(&self, slot: usize, name: &Value) -> Option<Value> {
        let f = self.fixed.as_ref()?;
        let v = f.slots.get(slot).filter(|v| v.tag() != abi::HOLE)?;
        f.shape.names[slot].same(name).then(|| v.clone())
    }

    /// Replace the value of a slot that belongs to the field `name`. Gives the value back when the
    /// table refuses, and otherwise what was there.
    pub(super) fn set_slot(&mut self, slot: usize, name: &Value, value: Value) -> Result<Value, Value> {
        if self.flags & (READONLY | CLOSED) != 0 { return Err(value); }
        match self.fixed.as_mut() {
            Some(f) if slot < f.slots.len() && f.shape.names[slot].same(name) => Ok(core::mem::replace(&mut f.slots[slot], value)),
            _ => Err(value),
        }
    }

    /// The position of the fixed field a key of hash `hash` names, whether it is set or not.
    fn slot_named(&self, hash: u64, same: &mut impl FnMut(&Value) -> bool) -> Option<usize> {
        let f = self.fixed.as_ref()?;
        f.shape.names.iter().enumerate().position(|(i, n)| Self::may_be(f, i, hash) && same(n))
    }

    pub fn frozen(&self) -> bool {
        self.flags & READONLY != 0
    }

    pub fn freeze(&mut self) {
        self.flags |= READONLY | CLOSED | SEALED;
    }

    pub fn from_items(kind: u32, items: Vec<Value>) -> Self {
        Self { items: Items::from(items), ..Self::new(kind) }
    }

    /// An unfrozen copy sharing every value.
    pub(super) fn copy(&self) -> Self {
        Self {
            kind: self.kind, items: self.items.clone(), map: self.map.clone(), proto: self.proto.clone(),
            name: self.name.clone(), linear: self.linear.clone(), weak: self.weak, opaque: false, counted: self.counted, appends: self.appends, scope: false, view: 0,
            meta: self.meta.clone(), flags: if self.frozen() { self.flags & !(READONLY | SEALED | CLOSED) } else { self.flags }, guard: (0, 0), absent: core::cell::Cell::new(0), keys: self.keys.clone(), labels: self.labels, hidden: self.hidden.clone(), fixed: self.fixed.clone(), direct: abi::Direct::default(),
        }
    }

    /// Replace the values for which `f` gives a replacement.
    pub(super) fn map_values(&mut self, mut f: impl FnMut(&Value) -> Res<Option<Value>>) -> Res<()> {
        for item in &mut self.items {
            if let Some(v) = f(item)? { *item = v; }
        }
        if let Some(fixed) = &mut self.fixed {
            for slot in fixed.slots.iter_mut().filter(|v| v.tag() != abi::HOLE) {
                if let Some(v) = f(slot)? { *slot = v; }
            }
        }
        for pos in 0..self.map.slots() {
            if let Some(Prop::Plain(v)) = self.map.val_mut(pos) {
                if let Some(new) = f(v)? { *v = new; }
            }
        }
        Ok(())
    }

    /// Live entries: the fields that are set in the fixed part, and the hashed part.
    pub fn entries(&self) -> usize {
        self.map.len() + self.fixed.as_ref().map_or(0, |f| f.slots.iter().filter(|v| v.tag() != abi::HOLE).count())
    }

    /// Whether no field is stored anywhere but, possibly, in the unset slots.
    pub(super) fn bare(&self) -> bool { self.map.is_empty() && self.count() == 0 }

    pub(super) fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        let (weak_keys, weak_values) = (self.weak & WEAK_KEYS != 0, self.weak & WEAK_VALUES != 0);
        let edges = self.items.iter().map(move |v| if weak_values { Edge::Weak(v) } else { Edge::Strong(v) })
            .chain(self.fixed.iter().flat_map(|f| f.slots.iter()).map(move |v| if weak_values { Edge::Weak(v) } else { Edge::Strong(v) }))
            .chain([&self.proto, &self.name, &self.meta, &self.keys].into_iter().map(Edge::Strong))
            .chain(self.linear.iter().map(Edge::Strong))
            .chain(self.hidden.iter().map(Edge::Strong))
            .chain(self.map.iter().flat_map(move |e| {
                let key = if weak_keys { Edge::Weak(&e.key) } else { Edge::Strong(&e.key) };
                let guard = (weak_keys && !weak_values).then_some(&e.key);
                core::iter::once(key).chain(e.val.edges().map(move |v| match (weak_values, guard) {
                    (true, _) => Edge::Weak(v),
                    (false, Some(g)) => Edge::Guarded(v, g),
                    (false, None) => Edge::Strong(v),
                }))
            }));
        trace_edges(edges, from, limit, visitor)
    }

    /// Drop the weak entries whose referent is garbage.
    pub(in crate::managed) fn sweep_weak(&mut self, mut garbage: impl FnMut(&GcBox<Payload>) -> bool) {
        if self.weak == 0 { return; }
        let (weak_keys, weak_values) = (self.weak & WEAK_KEYS != 0, self.weak & WEAK_VALUES != 0);
        if weak_values {
            for item in &mut self.items {
                if item.payload().is_some_and(&mut garbage) { *item = Value::HOLE; }
            }
            if let Some(f) = &mut self.fixed {
                for slot in f.slots.iter_mut() {
                    if slot.payload().is_some_and(&mut garbage) { *slot = Value::HOLE; }
                }
            }
        }
        let mut dead = Vec::new();
        for (pos, e) in self.map.iter_pos() {
            let key = weak_keys && e.key.payload().is_some_and(&mut garbage);
            let value = weak_values && e.val.edges().any(|v| v.payload().is_some_and(&mut garbage));
            if key || value { dead.push(pos); }
        }
        for pos in dead { self.map.remove(pos); }
    }

    /// The position of an entry: the fixed fields that are set come first, then the hashed part.
    pub(super) fn find(&self, hash: u64, mut same: impl FnMut(&Value) -> bool) -> Option<usize> {
        if let Some(f) = &self.fixed {
            let set = f.shape.names.iter().zip(f.slots.iter()).enumerate()
                .position(|(i, (name, v))| v.tag() != abi::HOLE && Self::may_be(f, i, hash) && same(name));
            if set.is_some() { return set; }
        }
        self.map.find(hash, |k| same(k)).map(|p| p + self.count())
    }

    pub(super) fn prop(&self, pos: usize) -> Option<Prop> {
        let fixed = self.count();
        if pos < fixed {
            return self.fixed.as_ref().map(|f| &f.slots[pos]).filter(|v| v.tag() != abi::HOLE).map(|v| Prop::Plain(v.clone()));
        }
        self.map.get(pos - fixed).map(|e| e.val.clone())
    }

    /// Keep `text`, equal to the text key of the entry at `pos`, as that key, so that
    /// [`Table::plain_at`] finds the entry by identity.
    /// Whether the key of the hashed entry at `pos` is the very object `key`. Fixed fields count
    /// as such, since their names are not replaced.
    pub(super) fn key_is(&self, pos: usize, key: &Value) -> bool {
        pos.checked_sub(self.count()).is_none_or(|at| self.map.key_at(at).is_some_and(|k| k.same(key)))
    }

    pub(super) fn adopt_key(&mut self, pos: usize, text: &Value) {
        let Some(at) = pos.checked_sub(self.count()) else { return };
        if let Some(k) = self.map.key_mut(at) {
            if k.is_text() && !k.same(text) { *k = text.clone(); }
        }
    }

    /// The plain value of the entry at `pos` when its key is the very object `key`.
    /// The plain value of the live entry at `pos` of the hashed part, behind the fixed slots,
    /// whose key is `key`.
    pub(super) fn plain_entry_at(&self, pos: usize, key: &Value) -> Option<&Value> {
        let e = self.map.get(pos.checked_sub(self.count())?)?;
        match &e.val {
            Prop::Plain(v) if e.key.same(key) => Some(v),
            _ => None,
        }
    }

    /// Whether a store may replace the value of an entry in place, with no hook to tell.
    pub(super) fn replaceable(&self) -> bool {
        self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.frozen()
    }

    /// Replace the plain value of the entry [`Table::plain_entry_at`] finds by `value`, which
    /// changes that value alone, where the table is [`Table::replaceable`]. Gives back the value it
    /// replaced, else `value`.
    pub(super) fn replace_plain_at(&mut self, pos: usize, key: &Value, value: Value) -> Result<Value, Value> {
        if !self.replaceable() || value.tag() == abi::HOLE { return Err(value); }
        let Some(at) = pos.checked_sub(self.count()) else { return Err(value) };
        if self.map.get(at).is_none_or(|e| !e.key.same(key)) { return Err(value); }
        match self.map.val_mut(at) {
            Some(Prop::Plain(v)) => Ok(core::mem::replace(v, value)),
            _ => Err(value),
        }
    }

    pub(super) fn plain_at(&self, pos: usize, key: &Value) -> Option<Value> {
        let fixed = self.count();
        if pos < fixed { return self.slot(pos, key); }
        match self.map.get(pos - fixed) {
            Some(e) if e.key.same(key) => match &e.val {
                Prop::Plain(v) => Some(v.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Replace the plain value of the entry at `pos` when its key is the very object `key`.
    /// Returns the old value, or the new one when that entry is another.
    pub(super) fn replace_at(&mut self, pos: usize, key: &Value, value: Value) -> Result<Value, Value> {
        let fixed = self.count();
        if pos < fixed {
            return match self.fixed.as_mut() {
                Some(f) if f.slots[pos].tag() != abi::HOLE && f.shape.names[pos].same(key) => Ok(core::mem::replace(&mut f.slots[pos], value)),
                _ => Err(value),
            };
        }
        let pos = pos - fixed;
        if self.map.get(pos).is_none_or(|e| !e.key.same(key)) { return Err(value); }
        match self.map.val_mut(pos) {
            Some(Prop::Plain(v)) => Ok(core::mem::replace(v, value)),
            _ => Err(value),
        }
    }

    pub(super) fn find_prop(&self, hash: u64, same: impl FnMut(&Value) -> bool) -> Option<Prop> {
        self.find(hash, same).and_then(|p| self.prop(p))
    }

    /// Store a property under a key. A plain value of a name in the fixed part goes to its slot,
    /// unless an accessor holds that name in the hashed part.
    pub(super) fn put(&mut self, hash: u64, key: &Value, value: Prop, mut same: impl FnMut(&Value) -> bool) -> Old {
        let mut value = value;
        let mut displaced = None;
        let named = self.slot_named(hash, &mut same);
        if self.grown() && (named.is_none() || !matches!(value, Prop::Plain(_))) && !self.dictionary() { return Old::Full; }
        if let Some(i) = named.filter(|_| self.fixed.is_some()) {
            let set = self.fixed.as_ref().is_some_and(|f| f.slots[i].tag() != abi::HOLE);
            if set || self.map.find(hash, |k| same(k)).is_none() {
                match value {
                    Prop::Plain(v) => {
                        let old = self.fixed.as_mut().map(|f| core::mem::replace(&mut f.slots[i], v));
                        return match old { Some(old) if set => Old::Prop(Prop::Plain(old)), _ => Old::Nothing };
                    }
                    accessor => {
                        if set { displaced = self.fixed.as_mut().map(|f| core::mem::replace(&mut f.slots[i], Value::HOLE)); }
                        value = accessor;
                    }
                }
            }
        }
        if let Some(p) = self.map.find(hash, |k| same(k)) {
            if let Some(slot) = self.map.val_mut(p) { return Old::Prop(core::mem::replace(slot, value)); }
        }
        if !self.map.try_reserve(1) { return Old::Full; }
        self.map.insert_new(hash, key.clone(), value);
        match displaced { Some(old) => Old::Prop(Prop::Plain(old)), None => Old::Nothing }
    }

    pub(super) fn take(&mut self, hash: u64, mut same: impl FnMut(&Value) -> bool) -> Option<crate::table::Entry<Value, Prop>> {
        if self.grown() && self.find(hash, &mut same).is_some() && !self.dictionary() { return None; }
        if let Some(f) = &mut self.fixed {
            let set = f.shape.names.iter().zip(f.slots.iter()).position(|(name, v)| v.tag() != abi::HOLE && same(name));
            if let Some(i) = set {
                let val = Prop::Plain(core::mem::replace(&mut f.slots[i], Value::HOLE));
                return Some(crate::table::Entry { hash, key: f.shape.names[i].clone(), val });
            }
        }
        let entry = self.map.find_remove(hash, |k| same(k))?;
        if !self.hidden.is_empty() { self.hidden.retain(|k| !k.same(&entry.key)); }
        Some(entry)
    }

    /// Make enumeration skip the entry (or stop skipping it). False when memory ran out.
    pub(super) fn set_hidden(&mut self, hash: u64, mut same: impl FnMut(&Value) -> bool, hidden: bool) -> bool {
        if !hidden && self.hidden.is_empty() { return true; }
        if !self.dictionary() { return false; }
        let Some(key) = self.map.find(hash, |k| same(k)).and_then(|at| self.map.get(at)).map(|e| e.key.clone()) else { return true };
        self.hidden.retain(|k| !k.same(&key));
        if !hidden { return true; }
        if self.hidden.try_reserve(1).is_err() { return false; }
        self.hidden.push(key);
        true
    }

    fn is_hidden(&self, key: &Value) -> bool { !self.hidden.is_empty() && self.hidden.iter().any(|k| k.same(key)) }

    /// An insertion takes the place of the entry removed last.
    pub(super) fn reuse_entries(&mut self) { self.map.set_reuse(true) }
    pub(super) fn reserve_entries(&mut self, n: usize) -> bool { self.map.try_reserve(n) }

    /// The next live hashed entry for a logical cursor that survives mutation.
    /// The cursor counts the slots of the fixed part first.
    pub(super) fn entry_at(&self, cursor: &mut u64) -> Option<(Value, Prop)> {
        let fixed = self.count() as u64;
        if let Some(f) = &self.fixed {
            while *cursor < fixed {
                let i = *cursor as usize;
                *cursor += 1;
                if f.slots[i].tag() != abi::HOLE { return Some((f.shape.names[i].clone(), Prop::Plain(f.slots[i].clone()))); }
            }
        }
        let mut hashed = *cursor - fixed;
        let found = loop {
            match self.map.next_from_cursor(&mut hashed) {
                Some((_, e)) if self.is_hidden(&e.key) => {}
                Some((_, e)) => break Some((e.key.clone(), e.val.clone())),
                None => break None,
            }
        };
        *cursor = fixed + hashed;
        found
    }

    /// The cursor of [`Table::entry_at`] that continues after the entry at `pos`, as [`Table::find`]
    /// gives it.
    pub(super) fn cursor_after(&self, pos: usize) -> u64 {
        let fixed = self.count();
        if pos < fixed { pos as u64 + 1 } else { fixed as u64 + self.map.cursor_after(pos - fixed) }
    }

    /// The keys that enumeration shows: the fixed fields that are set, then the hashed entries.
    pub(super) fn first_keys(&self) -> impl Iterator<Item = &Value> {
        self.fixed_keys().chain(self.map.iter().filter(|e| !self.is_hidden(&e.key)).map(|e| &e.key))
    }

    fn fixed_keys(&self) -> impl Iterator<Item = &Value> {
        self.fixed.iter().flat_map(|f| f.shape.names.iter().zip(f.slots.iter())).filter(|(_, v)| v.tag() != abi::HOLE).map(|(name, _)| name)
    }

    /// The keys of every field and hashed entry, also those that enumeration skips.
    pub(super) fn every_key(&self) -> impl Iterator<Item = &Value> {
        self.fixed_keys().chain(self.map.iter().map(|e| &e.key))
    }

    /// Store the element at `pos` of a sequence. Past the end, a `sparse` one
    /// grows and fills the gap with holes.
    pub(super) fn item_place(&mut self, pos: usize, value: Value, sparse: bool) -> Placed {
        let len = self.items.len();
        if let Some(slot) = self.items.get_mut(pos) { return Placed::Done(core::mem::replace(slot, value)); }
        if !sparse { return Placed::Bounds(value); }
        let gap = pos - len;
        if gap > MAX_GAP || self.items.try_reserve(gap + 1).is_err() { return Placed::Full; }
        self.items.extend((0..gap).map(|_| Value::HOLE));
        self.items.push(value);
        Placed::Done(Value::NIL)
    }

    /// Store `value` under the one-based `key` of an array part.
    pub(super) fn array_place(&mut self, key: i64, value: Value, removes: bool) -> Placed {
        let len = self.items.len();
        let Ok(slot) = usize::try_from(key.wrapping_sub(1)) else { return Placed::Elsewhere(value) };
        if slot < len {
            if !removes { return Placed::Done(core::mem::replace(&mut self.items[slot], value)); }
            if slot + 1 == len {
                let old = self.items.pop().unwrap_or(Value::NIL);
                self.trim();
                return Placed::Done(old);
            }
            return Placed::Done(core::mem::replace(&mut self.items[slot], Value::HOLE));
        }
        if slot != len { return Placed::Elsewhere(value); }
        if removes { return Placed::Done(Value::NIL); }
        if self.items.try_reserve(1).is_err() { return Placed::Full; }
        self.items.push(value);
        Placed::Done(Value::NIL)
    }

    /// Append a hole at the end of an array part, so a skipped value keeps
    /// the positions after it.
    pub(super) fn array_skip(&mut self, key: i64) -> bool {
        if usize::try_from(key.wrapping_sub(1)) != Ok(self.items.len()) { return true; }
        if self.items.try_reserve(1).is_err() { return false; }
        self.items.push(Value::HOLE);
        true
    }

    pub(super) fn trim(&mut self) {
        while self.items.last().is_some_and(|v| v.tag() == abi::HOLE) { self.items.pop(); }
    }

    /// Take the element designated by a language index out of a sequence part.
    pub(super) fn item_take(&mut self, array: bool, policy: u32, index: i64, sparse: bool) -> Option<Value> {
        let len = self.items.len();
        let pos = if array { array_slot(index, len)? } else { at(policy, index, len)? };
        if array {
            if pos + 1 == len {
                let old = self.items.pop();
                self.trim();
                return old;
            }
            return self.items.get_mut(pos).map(|s| core::mem::replace(s, Value::HOLE));
        }
        if sparse { return self.items.get_mut(pos).map(|s| core::mem::replace(s, Value::HOLE)); }
        Some(self.items.remove(pos))
    }
}

enum Edge<'a> {
    Strong(&'a Value),
    Weak(&'a Value),
    Guarded(&'a Value, &'a Value),
}

fn trace_edges<'a, V: Visitor<Payload>>(
    edges: impl Iterator<Item = Edge<'a>>, from: usize, limit: usize, visitor: &mut V,
) -> Option<usize> {
    let mut edges = edges.skip(from);
    for _ in 0..limit {
        match edges.next()? {
            Edge::Strong(v) => if let Some(t) = v.payload() { visitor.strong(t); },
            Edge::Weak(v) => if let Some(t) = v.payload() { visitor.weak(t); },
            Edge::Guarded(v, guard) => match (v.payload(), guard.payload()) {
                (Some(t), Some(g)) => visitor.guarded(t, g),
                (Some(t), None) => visitor.strong(t),
                _ => {}
            },
        }
    }
    edges.next().map(|_| from + limit)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Integer keys are positions of `items`, negative ones counting from the end by policy.
    Positional,
    /// Dense integer keys from one are `items`, the rest hash.
    Array,
    Hashed,
}

fn layout(kind: u32, rules: Rules) -> Layout {
    match kind {
        abi::LIST | abi::TUPLE | abi::VALUE => Layout::Positional,
        abi::MAP if rules.index() == ONE_BASED => Layout::Array,
        _ => Layout::Hashed,
    }
}

/// Whether the length of a table of `kind` is the number of elements of its array part.
pub(super) fn counts_array(kind: u32, rules: Rules) -> bool {
    kind == abi::MAP && layout(kind, rules) == Layout::Array
}

/// Kinds whose names are fields, with identity and prototype lookup.
/// Whether a container of the library shape `shape` finds the methods of its kind for any name,
/// where fields are its keys when `keys` holds.
pub(super) fn library_shape(shape: u64, keys: bool) -> bool {
    shape & 1 != 0 && (!keys || shape & 2 != 0)
}

fn fielded(kind: u32) -> bool {
    matches!(kind, abi::OBJECT | abi::CLASS | abi::VALUE)
}

/// Whether `space` reaches the own entry `key` of a container. A value type
/// also holds positional elements.
fn owns(rules: Rules, kind: u32, space: access::Space, key: &Value) -> bool {
    rules.has(Rules::FIELDS_ARE_KEYS)
        || fielded(kind) == (space == access::Space::Field)
        || kind == abi::VALUE && key.as_num().is_some()
}

/// The position of a language index in `len` elements.
fn at(policy: u32, index: i64, len: usize) -> Option<usize> {
    let word = if policy == FROM_END { i32::try_from(index).ok()? as u32 } else { u32::try_from(index).ok()? };
    position(policy, word, u32::try_from(len).unwrap_or(u32::MAX)).map(|p| p as usize)
}

fn array_slot(index: i64, len: usize) -> Option<usize> {
    let slot = usize::try_from(index.checked_sub(1)?).ok()?;
    (slot < len).then_some(slot)
}

/// Where a write at a language index lands. It may be at or past the end.
fn slot_for_write(policy: u32, index: i64, len: usize) -> Option<usize> {
    let pos = if policy == ONE_BASED {
        index.checked_sub(1)?
    } else if policy == FROM_END && index < 0 {
        i64::try_from(len).ok()?.checked_add(index)?
    } else {
        index
    };
    usize::try_from(pos).ok()
}

/// The `ON_*` kind of a value, which selects its entries in the method table.
pub fn receiver_kind(v: &Value) -> Option<u8> {
    match v.tag() {
        abi::NIL => Some(abi::ON_NIL),
        abi::BOOL => Some(abi::ON_BOOL),
        abi::INT | abi::NUM | abi::INT32 | abi::FLOAT32 => Some(abi::ON_NUMBER),
        abi::NATIVE => Some(abi::ON_FUNCTION),
        abi::TEXT | abi::SHORT => Some(abi::ON_TEXT),
        abi::REF => {
            let guard = v.payload()?.try_borrow().ok()?;
            Some(match &guard.kind {
                Kind::Text(_) => abi::ON_TEXT,
                Kind::Dynamic(Object::Table(t)) => match t.kind {
                    abi::LIST => abi::ON_LIST,
                    abi::MAP => abi::ON_MAP,
                    abi::SET if t.frozen() => abi::ON_FROZEN_SET,
                    abi::SET => abi::ON_SET,
                    abi::TUPLE => abi::ON_TUPLE,
                    _ => abi::ON_OBJECT,
                },
                Kind::Dynamic(Object::Function(_)) => abi::ON_FUNCTION,
                Kind::Dynamic(Object::Iterator(_)) => abi::ON_ITERATOR,
                #[cfg(feature = "aot-regex")]
                Kind::Dynamic(Object::Regex(_)) => abi::ON_REGEX,
                #[cfg(feature = "aot-bigint")]
                Kind::Dynamic(Object::Big(_)) => abi::ON_BIGINT,
                #[cfg(feature = "aot-buffer")]
                Kind::Dynamic(Object::Typed(_)) => abi::ON_TYPED,
                #[cfg(feature = "aot-buffer")]
                Kind::Dynamic(Object::Bytes(_)) => abi::ON_BUFFER,
                #[cfg(feature = "aot-buffer")]
                Kind::Dynamic(Object::Frozen(_)) => abi::ON_BUFFER,
                #[cfg(feature = "aot-fiber")]
                Kind::Dynamic(Object::Fiber(f)) => f.receiver_kind(),
                _ => return None,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_follow_the_index_policy() {
        assert_eq!(at(ONE_BASED, 1, 3), Some(0));
        assert_eq!(at(ONE_BASED, 0, 3), None);
        assert_eq!(at(FROM_END, -1, 3), Some(2));
        assert_eq!(at(FROM_END, -4, 3), None);
        assert_eq!(at(crate::aot_abi::ZERO_BASED, -1, 3), None);
        assert_eq!(slot_for_write(ONE_BASED, 4, 3), Some(3));
        assert_eq!(slot_for_write(FROM_END, -2, 3), Some(1));
        assert_eq!(slot_for_write(FROM_END, -5, 3), None);
    }

    #[test]
    fn array_part_keeps_a_border() {
        let mut t = Table::new(abi::MAP);
        for k in 1..=3 {
            assert!(matches!(t.array_place(k, Value::int(k), false), Placed::Done(_)));
        }
        assert!(matches!(t.array_place(5, Value::int(5), false), Placed::Elsewhere(_)));
        assert!(matches!(t.array_place(2, Value::NIL, true), Placed::Done(_)));
        assert_eq!(t.items.len(), 3);
        assert!(matches!(t.array_place(3, Value::NIL, true), Placed::Done(_)));
        assert_eq!(t.items.len(), 1);
    }

    #[test]
    fn sequence_writes_respect_sparseness() {
        let mut t = Table::from_items(abi::LIST, vec![Value::int(1)]);
        assert!(matches!(t.item_place(3, Value::int(9), false), Placed::Bounds(_)));
        assert!(matches!(t.item_place(1, Value::int(2), false), Placed::Bounds(_)));
        assert!(matches!(t.item_place(1, Value::int(2), true), Placed::Done(_)));
        assert!(matches!(t.item_place(4, Value::int(9), true), Placed::Done(_)));
        assert_eq!(t.items.len(), 5);
        assert_eq!(t.items[2].tag(), abi::HOLE);
    }
}
