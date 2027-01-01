//! Tables of the dynamic tier: lists, tuples, maps, sets, objects, classes and
//! value types behind one payload. The rules in [`crate::aot_abi::dynamic`]
//! decide how keys, fields and positions behave.
use super::*;
use crate::aot_abi::{dynamic::PLAIN_LIST, position, FROM_END, ONE_BASED};
use crate::table::{Entry, OrderedMap};
use alloc::rc::Rc;
use core::ptr::NonNull;
pub use items::Items;

mod absent;
mod access;
mod bare;
mod births;
mod cursor;
mod declared;
pub(super) mod described;
mod functions;
mod images;
mod items;
mod joined;
mod keys;
pub(super) use keys::{counted, ordinary_name, NameSet, Places};
#[cfg(target_pointer_width = "64")]
pub(super) use keys::Probe;
mod known;
mod lookups;
mod placed;
pub(in crate::managed::dynamic) mod plain;
mod proto;
mod sequence;
mod services;
mod spares;

pub use cursor::Cursor;
pub use functions::{Extras, ExtrasBox, Function, Views};
pub use services::*;
pub(in crate::managed::dynamic) use births::Births;
pub(in crate::managed::dynamic) use images::{burial, walk, Images, KIND, PROTOTYPE};
pub(in crate::managed::dynamic) use joined::Joins;
pub(in crate::managed::dynamic) use known::Known;
pub(in crate::managed::dynamic) use lookups::Lookups;
pub(in crate::managed::dynamic) use proto::Unhooked;
pub(in crate::managed::dynamic) use spares::Spares;
pub(in crate::managed) use bare::{Bare, Seen};
use bare::lasting;
pub(in crate::managed::dynamic) use bare::Opened;
pub(in crate::managed) use placed::{slab_budget, InSlot, NewTable, TableBox, TABLE_SLOTS};
pub(in crate::managed::dynamic) use proto::GUARD_CALL;

/// Read named properties without building a temporary table for a record.
/// A list that has only elements can never supply an own named property.
#[derive(Clone, Copy)]
enum Properties<'a> {
    Bare(&'a Bare, &'a Held),
    Table(&'a Table),
}

impl Value {
    #[inline]
    fn read_properties<T>(&self, read: impl FnOnce(Properties<'_>) -> T) -> Option<T> {
        let payload = self.payload()?.borrow();
        match &payload.kind {
            Kind::Dynamic(Object::Bare(b)) => Some(read(Properties::Bare(b, &lasting(payload.shape)))),
            Kind::Dynamic(Object::Table(t)) => Some(read(Properties::Table(t))),
            _ => None,
        }
    }
}

impl<'a> Properties<'a> {
    /// A compact object cannot have separate fields. The full table may
    /// divert the read to another namespace.
    fn field_kind(self) -> Option<u32> {
        match self {
            Self::Bare(..) => Some(abi::OBJECT),
            Self::Table(t) => (!t.separate).then_some(t.kind),
        }
    }

    /// The caller has found an own field. Unlike an indexed cache, a
    /// field site may also describe an instance with a fixed layout.
    fn shape_at(self, at: usize) -> Option<u64> {
        match self {
            Self::Bare(_, shape) => Some(shape.address()),
            Self::Table(t) => t.shape_at(at),
        }
    }

    fn plain_value(self, pos: usize, key: Option<&Value>) -> Option<&'a Value> {
        match self {
            Self::Bare(b, shape) => shape.plain_slot(b.fields(), pos, key),
            Self::Table(t) => t.plain_value(pos, key),
        }
    }

    fn find(self, hash: u64, same: impl FnMut(&Value) -> bool) -> Option<usize> {
        match self {
            Self::Bare(b, shape) => shape.find_slot(b.fields(), hash, same),
            Self::Table(t) => t.find(hash, same),
        }
    }

    fn object(self) -> bool {
        match self {
            Self::Bare(..) => true,
            Self::Table(t) => t.kind == abi::OBJECT && t.flags & BOXED == 0 && t.keys.is_nil(),
        }
    }

    fn lacks(self) -> u64 {
        match self {
            Self::Bare(_, shape) => shape.lacks.get(),
            Self::Table(t) => t.lacks(),
        }
    }

    fn cache_shape(self, at: usize) -> Option<u64> {
        match self {
            Self::Table(t) if t.kind != abi::OBJECT || !t.grown() || t.direct.shape == 0 => None,
            _ => self.shape_at(at),
        }
    }
}

/// Only Plain may occupy a writable shape slot. Descriptors live in the
/// dictionary, so installing one also invalidates existing slot addresses.
#[derive(Clone, Debug)]
#[repr(u32)]
pub enum Prop {
    Plain(Value),
    Getset(Box<Getset>),
    /// Non-writable data, with its configurable bit.
    Locked(bool, Value),
}

#[derive(Clone, Debug)]
pub struct Getset {
    pub get: Value,
    pub set: Value,
    pub configurable: bool,
}

impl Prop {
    fn edges(&self) -> impl Iterator<Item = &Value> {
        let (first, second) = match self {
            Self::Plain(v) | Self::Locked(_, v) => (v, None),
            Self::Getset(g) => (&g.get, Some(&g.set)),
        };
        core::iter::once(first).chain(second)
    }
}

/// Weak parts of a table.
pub const WEAK_KEYS: u8 = 1;
pub const WEAK_VALUES: u8 = 2;

/// What few tables have: a table has it in a box of its own from the first change on, and reads as
/// [`Rest::NONE`] before.
#[derive(Clone)]
pub struct Rest {
    /// The name of a class.
    pub name: Value,
    /// The ancestors of a class in resolution order, without the class itself.
    pub linear: Vec<Value>,
    /// For a class: the table whose roles apply to the class itself, or NIL.
    pub meta: Value,
    /// A list of the callables that hash and compare the keys, or NIL for the default rules.
    pub keys: Value,
    /// The property table of a collection, allocated on the first write, or the
    /// text whose units an object presents as its own properties. Both are traced.
    properties: Value,
    /// The type codes a program labelled the keys and the values with. A labelled list or map keeps the class of its elements in `name`.
    pub labels: (u32, u32),
    /// The stored keys of properties that enumeration skips.
    hidden: Vec<Value>,
    pub weak: u8,
    /// An object that is only an identity and a prototype, named apart in the kind names.
    pub opaque: bool,
    /// The guard bits of the roles this table holds as a prototype, and the epoch they were read at.
    pub guard: (u32, u8),
    /// The entries of a table of the library that compiled code takes to be as declared.
    declared: Option<Box<declared::Declared>>,
    /// Of a table that is [`WATCHED`]: the hashes, in order, of the names the lookups asked it for. A change of
    /// another entry does not count. None where any change does.
    relied: Option<Vec<u64>>,
    /// The values that compiled code finds by their addresses.
    places: Vec<Place>,
}

/// Where the plain value of a field lies, which compiled code goes by while no change is counted. See
/// [`abi::LOOKUP_PLACE`].
#[derive(Clone)]
struct Place {
    at: usize,
    pos: usize,
    /// The hash of the name.
    name: u64,
    /// Compiled code replaces it there, too.
    writes: bool,
}

/// The most places of one table.
const MOST_PLACES: usize = 64;

impl Rest {
    const NONE: Self = Self {
        name: Value::NIL, linear: Vec::new(), meta: Value::NIL, keys: Value::NIL, properties: Value::NIL, labels: (0, 0), hidden: Vec::new(),
        weak: 0, opaque: false, guard: (0, 0), declared: None, places: Vec::new(), relied: None,
    };
}

static NONE: Rest = Rest::NONE;

/// The [`Rest`] of a table, of which a table without any owns nothing.
#[derive(Clone, Default)]
pub struct RestBox(Option<Box<Rest>>);

impl core::ops::Deref for RestBox {
    type Target = Rest;
    #[inline]
    fn deref(&self) -> &Rest { match &self.0 { Some(rest) => rest, None => &NONE } }
}

impl core::ops::DerefMut for RestBox {
    fn deref_mut(&mut self) -> &mut Rest { self.0.get_or_insert_with(|| Box::new(Rest::NONE)) }
}

/// The attributes in [`Rest`] read and write as fields of the table. Writing one makes the box, so a
/// write that would change nothing is better left out.
impl core::ops::Deref for Table {
    type Target = Rest;
    #[inline]
    fn deref(&self) -> &Rest { &self.rest }
}

impl core::ops::DerefMut for Table {
    fn deref_mut(&mut self) -> &mut Rest { &mut self.rest }
}

/// What compiled code follows comes first, next to the fields in the slot of the object.
#[repr(C)]
pub struct Table {
    direct: abi::Direct,
    /// The fixed fields of an instance of a class with a layout. On such a class it only holds the shape its instances get.
    fixed: Option<Fixed>,
    /// The prototype of an object, the first base of a class, or the
    /// metatable of a map.
    pub proto: Value,
    /// Elements of lists, tuples and value types, and the dense array part of
    /// a map whose keys count from one.
    pub items: Items,
    map: Entries,
    rest: RestBox,
    /// The hooks, one bit each, this table was found not to hold as own fields since it last changed.
    pub absent: core::cell::Cell<u64>,
    /// The shape compiled code saw when `absent` was noted. A field added in place leads to
    /// another one, which ends what was noted.
    absent_at: core::cell::Cell<u64>,
    /// For a class: where the construction of its instances was kept last, or `u32::MAX`.
    pub(super) made: core::cell::Cell<u32>,
    pub kind: u32,
    /// Bits the program sets on a table: [`CLOSED`] and [`HAS_MEMBERS`].
    pub flags: u8,
    /// How [`Table::expose`] described the elements last, as `VIEW_` bits, for
    /// [`Table::expose_items`].
    view: u8,
    /// A map whose length is the number of elements of its array part, as the program's rules say.
    pub(super) counted: bool,
    /// A map whose array part grows by one more element at its end with no hook in the way, as the
    /// program's rules say: compiled code may append in place.
    pub(super) appends: bool,
    /// The table of the globals: every change to it counts in [`writes`], and compiled code
    /// stores in none of its fields.
    pub(super) scope: bool,
    /// Field and index operations address properties, only collection operations address entries.
    pub(super) separate: bool,
    /// The table of the globals, where a name that it lacks is behind cached reads: a change of the names in `relied`
    /// counts in [`changes`] too, and compiled code may still store the others.
    pub(super) awaited: bool,
    /// No entry is named like a method of the library or a hook: found by a look at the keys, and kept
    /// while entries of other names come and go. See [`Context::t_quick_store`].
    #[cfg_attr(not(target_pointer_width = "64"), allow(dead_code))]
    pub(super) unnamed: bool,
    /// Whether there are [`Rest::places`].
    pub(super) placed: bool,
    /// How many digits the number of entries had, in base two, when all of many keys were looked at for that, or 0.
    /// They are looked at again when there are twice as many.
    #[cfg_attr(not(target_pointer_width = "64"), allow(dead_code))]
    pub(super) looked: u8,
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
    fn take_all(&mut self) -> Option<OrderedMap<Value, Prop>> { self.0.as_mut().map(|m| m.take_all()) }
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
#[repr(C)]
pub(super) struct Shape {
    slots: abi::ShapeSlots,
    spares: abi::Spares,
    pub(super) names: Box<[Value]>,
    /// For a shape that grows: the hash of every name, and the kind of the tables that have it.
    grown: Option<(Box<[u64]>, u32)>,
    /// How many names the shapes of the same root can still get.
    room: Rc<core::cell::Cell<usize>>,
    /// How much of that is left for shapes with a name made as the program ran. See [`MAX_MADE`].
    made: Rc<core::cell::Cell<usize>>,
    /// The shapes one more name leads to, by the hash of that name.
    next: core::cell::RefCell<Vec<Rc<Shape>>>,
    /// Removing the most recently added own property can restore the
    /// preceding shape. A child must never keep its parent alive.
    previous: alloc::rc::Weak<Shape>,
    /// The shapes that lack one of the names but the last, by the slot of that name.
    lesser: core::cell::RefCell<Vec<(usize, alloc::rc::Weak<Shape>)>>,
    /// How many names the shapes hold that removals made on the way to this one. See [`MAX_CHURN`].
    churn: core::cell::Cell<usize>,
    /// A layout the program keeps until it ends, as it keeps every grown shape.
    kept: bool,
    /// What the fields of a layout declare, in slot order. Empty when none declares anything.
    declared: Box<[Declared]>,
    /// Whether an object can get all the names at once by a copy, once known. See
    /// [`Context::t_spread_slots`].
    spreads: core::cell::Cell<Option<bool>>,
    /// The names as a list that nothing changes, once a program went over them.
    listed: core::cell::OnceCell<Value>,
    /// The hooks that are known to be none of the names, one bit each.
    lacks: core::cell::Cell<u64>,
    /// Whether an object without a prototype is known to answer to no whole number while that is all it has.
    numberless: core::cell::Cell<bool>,
    pub(super) spelled: core::cell::OnceCell<Rc<Spelled>>,
}

/// The names of a shape the way a writer puts them in a text, one after the other, and where each ends.
pub(super) struct Spelled {
    /// What tells the ways to write them apart. Zero for one that is not kept.
    pub(super) form: u64,
    pub(super) text: alloc::string::String,
    pub(super) ends: Vec<usize>,
}

/// What a field of a layout holds, which every store keeps to.
#[derive(Clone)]
pub(super) enum Declared {
    Any,
    /// A number or bool of this tag.
    Tag(u32),
    Text,
    /// NIL, or an instance of a class whose slots start with these names.
    Object(Rc<[Value]>),
}

/// The fields an object that starts without any has room for in its slot.
const FIRST_ROOM: usize = 4;

/// The most names a shape grows to. A table with more keeps its fields in the hashed part.
pub(in crate::managed::dynamic) const MAX_GROWN: usize = 64;
/// The most names all shapes grown from one root hold together. Every shape has its own copy of its names,
/// so this bounds their memory, whatever a program adds in whatever order.
const MAX_NAMES: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Minimal => 1 << 11,
    _ => 1 << 18,
};

/// How much of [`MAX_NAMES`] objects can use by getting and losing names nothing had before. One that did this
/// keeps its fields in the hashed part from then on.
const MAX_CHURN: usize = MAX_NAMES / 16;

/// How much of [`MAX_NAMES`] is for shapes with a name that the program made as it ran. An object that takes
/// any keys can have more of these than are worth a shape.
const MAX_MADE: usize = MAX_NAMES / 8;

impl Shape {
    /// Whether `hash` may be the hash of the name of slot `i`.
    fn may_be(&self, i: usize, hash: u64) -> bool {
        self.grown.as_ref().is_none_or(|g| g.0.get(i) == Some(&hash))
    }

    fn find_slot(&self, fields: &[Value], hash: u64, mut same: impl FnMut(&Value) -> bool) -> Option<usize> {
        self.names.iter().zip(fields).enumerate()
            .position(|(i, (name, v))| v.tag() != abi::HOLE && self.may_be(i, hash) && same(name))
    }

    fn plain_slot<'a>(&self, fields: &'a [Value], at: usize, key: Option<&Value>) -> Option<&'a Value> {
        let value = fields.get(at)?;
        if key.is_some_and(|k| !self.names[at].same(k)) { return None; }
        (value.tag() != abi::HOLE).then_some(value)
    }

    /// The fields of a class with a layout.
    pub(super) fn layout(names: Box<[Value]>, kept: bool) -> Self {
        Self { slots: Default::default(), spares: Default::default(), names, grown: None, room: Rc::default(), made: Rc::default(), next: core::cell::RefCell::new(Vec::new()), previous: Default::default(), lesser: Default::default(), churn: Default::default(), kept, declared: Box::default(), spreads: Default::default(), listed: Default::default(), lacks: Default::default(), numberless: Default::default(), spelled: Default::default() }
    }

    pub(super) fn declaring(self, declared: Box<[Declared]>) -> Self { Self { declared, ..self } }

    /// The shape without names that the tables of `kind` grow from.
    pub(super) fn root(kind: u32) -> Rc<Self> {
        Rc::new(Self { slots: Default::default(), spares: Default::default(), names: Box::default(), grown: Some((Box::default(), kind)), room: Rc::new(core::cell::Cell::new(MAX_NAMES)), made: Rc::new(core::cell::Cell::new(MAX_MADE)), next: core::cell::RefCell::new(Vec::new()), previous: Default::default(), lesser: Default::default(), churn: Default::default(), kept: true, declared: Box::default(), spreads: Default::default(), listed: Default::default(), lacks: Default::default(), numberless: Default::default(), spelled: Default::default() })
    }

    fn grows(&self) -> bool { self.grown.is_some() }

    /// What records of `kind` with the same own fields share, which the program keeps until it ends. Deletion or
    /// extension goes through the usual dictionary.
    #[cfg(feature = "aot-regex")]
    pub(super) fn shared_fields(ctx: &Context, kind: u32, fields: &[&str]) -> Res<Rc<Self>> {
        let (mut names, mut hashes) = (Vec::new(), Vec::new());
        ctx.try_storage(|| names.try_reserve_exact(fields.len()).ok())?;
        ctx.try_storage(|| hashes.try_reserve_exact(fields.len()).ok())?;
        for field in fields {
            let key = ctx.new_text(field)?;
            hashes.push(ctx.hash(&key)?);
            names.push(key);
        }
        let mut shape = Self::layout(names.into_boxed_slice(), true);
        shape.grown = Some((hashes.into_boxed_slice(), kind));
        Ok(Rc::new(shape))
    }

    /// Whether no other shape can have this one's address while the program runs, so the address
    /// names it to compiled code.
    fn lasting(&self) -> bool { self.kept }

    /// The shape with `key`, of hash `hash`, after these names. None when it may not grow.
    fn with(self: &Rc<Self>, key: &Value, hash: u64) -> Option<Rc<Self>> {
        let (hashes, kind) = self.grown.as_ref()?;
        let last = |s: &Shape| s.grown.as_ref().and_then(|g| g.0.last().copied()).unwrap_or(0);
        let at = self.next.borrow().partition_point(|s| last(s) < hash);
        if let Some(found) = self.next.borrow()[at..].iter().take_while(|s| last(s) == hash).find(|s| s.names.last().is_some_and(|n| n.same(key))) {
            return Some(found.clone());
        }
        let count = self.names.len();
        if count >= MAX_GROWN { return None; }
        let room = self.room.get().checked_sub(count + 1)?;
        let of_made = self.names.iter().chain([key]).any(MadeNames::has);
        let made = self.made.get().checked_sub(if of_made { count + 1 } else { 0 })?;
        let (mut names, mut more) = (Vec::new(), Vec::new());
        if names.try_reserve_exact(count + 1).is_err() || more.try_reserve_exact(count + 1).is_err() { return None; }
        names.extend(self.names.iter().cloned());
        names.push(key.clone());
        more.extend_from_slice(hashes);
        more.push(hash);
        let shape = Rc::new(Self {
            slots: Default::default(), spares: Default::default(), names: names.into_boxed_slice(), grown: Some((more.into_boxed_slice(), *kind)), room: self.room.clone(), made: self.made.clone(), next: core::cell::RefCell::new(Vec::new()),
            previous: Rc::downgrade(self), lesser: Default::default(), churn: self.churn.clone(), kept: true, declared: Box::default(), spreads: Default::default(), listed: Default::default(), lacks: Default::default(), numberless: Default::default(), spelled: Default::default(),
        });
        if self.next.borrow_mut().try_reserve(1).is_err() { return None; }
        self.next.borrow_mut().insert(at, shape.clone());
        self.room.set(room);
        self.made.set(made);
        Some(shape)
    }

    /// The shape with these names but the one at `at`, in the same order. None when it may not be made.
    fn without(&self, at: usize) -> Option<Rc<Self>> {
        if at + 1 == self.names.len() { return self.previous.upgrade(); }
        if let Some((_, lesser)) = self.lesser.borrow().iter().find(|l| l.0 == at) { return lesser.upgrade(); }
        if self.churn.get() >= MAX_CHURN { return None; }
        let hashes = &self.grown.as_ref()?.0;
        let mut to = self.previous.upgrade()?;
        while to.names.len() > at { to = to.previous.upgrade()?; }
        let room = self.room.get();
        for (name, hash) in self.names.iter().zip(hashes).skip(at + 1) { to = to.with(name, *hash)?; }
        let made = room - self.room.get();
        if made != 0 { to.churn.set(self.churn.get() + made); }
        let mut lesser = self.lesser.borrow_mut();
        lesser.try_reserve(1).ok()?;
        lesser.push((at, Rc::downgrade(&to)));
        Some(to)
    }
}

/// A shape on the program's growth tree lives until the program ends.
/// Only those addresses have [`abi::GROWN_LASTING`] set, so compiled code
/// can replace one by the next. Temporary families also have field hashes
/// but each table must keep an owner after the family's creator is gone.
pub(super) struct Held(u64);

impl Held {
    pub(super) fn of(shape: &Rc<Shape>) -> Self {
        if shape.grows() && shape.lasting() { return Self(Rc::as_ptr(shape) as usize as u64 | abi::GROWN_LASTING); }
        Self(Rc::into_raw(shape.clone()) as usize as u64)
    }

    fn pointer(&self) -> *const Shape { self.address() as usize as *const Shape }

    pub(super) fn address(&self) -> u64 { self.0 & !abi::GROWN_LASTING }

    pub(super) fn share(&self) -> Rc<Shape> {
        // SAFETY: the shape is alive, and the count taken here is the one the result owns.
        unsafe {
            Rc::increment_strong_count(self.pointer());
            Rc::from_raw(self.pointer())
        }
    }
}

impl core::ops::Deref for Held {
    type Target = Shape;
    fn deref(&self) -> &Shape {
        // SAFETY: this counts an owner of the shape, or the open program keeps it.
        unsafe { &*self.pointer() }
    }
}

impl Clone for Held {
    fn clone(&self) -> Self {
        // SAFETY: a counted shape is alive.
        if self.0 & abi::GROWN_LASTING == 0 { unsafe { Rc::increment_strong_count(self.pointer()) } }
        Self(self.0)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: gives up the one count this has.
        if self.0 & abi::GROWN_LASTING == 0 { unsafe { Rc::decrement_strong_count(self.pointer()) } }
    }
}

/// The fixed part of a table: a slot for every name of the shape. A slot of a layout is HOLE until
/// the field is set, and a name is either in its slot or, with a getter and setter, in the hashed
/// part. A grown shape has no hashed part beside it and no HOLE in its slots. Compiled code adds a
/// field in place (see [`abi::Direct::grown`]).
#[derive(Clone)]
#[repr(C)]
pub(super) struct Fixed {
    shape: Held,
    slots: Items,
}

impl Fixed {
    #[cfg(test)]
    fn with_room(shape: Held, room: usize) -> Option<Self> {
        let mut slots = Items::new();
        if room != 0 { slots.try_reserve_exact(room).ok()?; }
        Some(Self { shape, slots })
    }

    /// The part a class with a layout has: the shape alone.
    pub(super) fn bare(shape: &Rc<Shape>) -> Self { Self { shape: Held::of(shape), slots: Items::new() } }

    /// Advance only when the new value and its slot can both be committed.
    fn append(&mut self, next: &Rc<Shape>, value: Value) -> Result<usize, Value> {
        let at = self.slots.len();
        if at == self.slots.capacity() && self.slots.try_reserve(1).is_err() { return Err(value); }
        self.slots.push(value);
        self.shape = Held::of(next);
        Ok(at)
    }

    /// Reserve all slots before taking ownership of any field values.
    #[cfg(test)]
    pub(super) fn filled(shape: Rc<Shape>, values: impl ExactSizeIterator<Item = Value>) -> Option<Self> {
        if values.len() != shape.names.len() { return None; }
        let mut fixed = Self::with_room(Held::of(&shape), values.len())?;
        fixed.slots.extend(values);
        Some(fixed)
    }
}

/// A table that refuses new fields. On a class, its instances are born with it.
pub const CLOSED: u8 = 1;
/// A class holds a member with the roles `MemberWrite` or `MemberErase`.
pub const HAS_MEMBERS: u8 = 2;
/// A class that may not be instantiated: its refusal message is stored under the key `\0refusal`.
pub const REFUSES: u8 = 4;
/// A wrapper with special key semantics. It either presents text elements or
/// stands for a value under the key named by `NAME_BOXED`.
pub const BOXED: u8 = 8;
/// A table whose entries cannot be removed.
pub const SEALED: u8 = 16;
/// A table whose entries cannot be changed. Frozen is this with `CLOSED` and `SEALED`.
pub const READONLY: u8 = 32;
/// A table a cached lookup went through: the changes to it that the lookup can see count in [`changes`].
pub const WATCHED: u8 = 64;
/// A member that stands for the receiver's own entry under the name it is found by: reading,
/// writing and erasing it are those of that entry, so it changes nothing about field access.
pub const OWN_MEMBER: u8 = 128;

/// The hashes of the names that a lookup asked tables for, or None when it saw more of them.
pub(super) type Names<'a> = Option<&'a [u64]>;

use lumen_common::shared::Word as Count;

/// A count for the whole process. In the unit tests every thread has its own, as they ask how it goes on.
macro_rules! count {
    ($name:ident) => {
        fn $name() -> &'static Count {
            #[cfg(not(test))]
            {
                static COUNT: Count = Count::new(0);
                &COUNT
            }
            #[cfg(test)]
            {
                std::thread_local!(static COUNT: &'static Count = Box::leak(Box::new(Count::new(0))));
                COUNT.with(|c| *c)
            }
        }
    };
}

/// Count one more up to `most`. The count never goes back, whatever other threads do: what was found at one that
/// was there before would hold again.
fn one_more(count: &Count, most: u32) {
    if count.get() < most { count.update(|n| (n < most).then_some(n + 1)); }
}

count!(change_count);

/// How often a watched table changed, or `u32::MAX` once that many changes stopped the caches.
pub(super) fn changes() -> u32 { change_count().get() }

/// Where compiled code reads [`changes`].
pub(super) fn changes_address() -> u64 { change_count().as_ptr() as usize as u64 }

pub(super) fn changed() { one_more(change_count(), u32::MAX); }

count!(write_count);

/// How often the globals changed. It stops at `u32::MAX - 1`, and no global read is kept then.
pub(super) fn writes() -> u32 { write_count().get() }

/// Where compiled code reads [`writes`].
pub(super) fn writes_address() -> u64 { write_count().as_ptr() as usize as u64 }

pub(super) fn wrote() { one_more(write_count(), u32::MAX - 1); }

/// How [`abi::Direct::proto`] names the prototype `proto` of a table.
pub(super) fn proto_key(proto: &Value) -> u64 {
    match proto.handle() {
        Some(at) => at as usize as u64,
        None if proto.tag() == abi::NULL => abi::NO_METHODS,
        None => 1,
    }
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
/// The elements are borrowed (see [`Items::borrowing`]), so that compiled code changes none.
const VIEW_BORROWS: u8 = 32;
const _: () = assert!(plain::UNSEEN & (VIEW_PLAIN | VIEW_WRITES | VIEW_COUNTS | VIEW_APPENDS | VIEW_SLOTS | VIEW_BORROWS) == 0);

/// A compiled scan compares readable + 1 with count in 32 bits. A
/// shortened prefix must never look complete, even at the service marker.
#[inline]
fn element_bounds(len: usize, plain: bool, counts: bool) -> (u32, u32) {
    if !plain { return (0, 0); }
    let readable = len.min((u32::MAX - 1) as usize) as u32;
    assert!(readable < u32::MAX);
    let count = if counts && readable as usize == len { readable + 1 } else { 0 };
    (readable, count)
}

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
            kind, items: Items::new(), map: Entries::default(), proto: Value::NIL, rest: RestBox::default(),
            counted: false, appends: false, separate: false, scope: false, awaited: false, view: 0, flags: 0, unnamed: false, placed: false, looked: 0, absent: core::cell::Cell::new(0), absent_at: core::cell::Cell::new(0), made: core::cell::Cell::new(u32::MAX), fixed: None, direct: abi::Direct::default(),
        }
    }

    /// The table may be a prototype or the scope behind cached reads.
    /// Even a change confined to the indexed items can shadow a key.
    pub(super) fn note_write(&self) { self.note_entry(|| None); }

    /// [`Table::note_write`] after a change to the one entry whose key has the hash `name`, when that is known.
    pub(super) fn note_entry(&self, name: impl FnOnce() -> Option<u64>) {
        self.absent.set(0);
        let watched = self.flags & WATCHED != 0;
        let seen = || match &self.relied {
            Some(names) => name().is_none_or(|name| names.binary_search(&name).is_ok()),
            None => true,
        };
        if (self.awaited || watched) && seen() { changed(); }
        if self.scope { wrote(); }
        if watched || self.scope { self.check_declared(); }
    }

    /// Whether a change of an entry named like one of `names`, or any change without them, does not count yet.
    pub(super) fn overlooks(&self, names: Names) -> bool {
        self.flags & WATCHED == 0 || self.relied.as_ref().is_some_and(|known| {
            names.is_none_or(|names| names.iter().any(|name| known.binary_search(name).is_err()))
        })
    }

    /// Let such changes count from now on. Answers whether what compiled code sees changes with that: it stores
    /// in no table that is watched.
    pub(super) fn watch(&mut self, names: Names) -> bool {
        let first = self.flags & WATCHED == 0;
        self.flags |= WATCHED;
        match names {
            None => {
                if self.relied.is_some() { self.relied = None; }
                self.keep_writes_from(None);
            }
            Some(names) => {
                if first && !self.awaited { self.relied = Some(Vec::new()); }
                self.rely(names);
            }
        }
        first
    }

    fn rely(&mut self, names: &[u64]) {
        self.keep_writes_from(Some(names));
        for name in names {
            let Some(known) = self.relied.as_mut() else { return };
            let Err(at) = known.binary_search(name) else { continue };
            if known.try_reserve(1).is_ok() { known.insert(at, *name); } else { self.relied = None; }
        }
    }

    /// Have compiled code replace no value of the entries `names`, or of any, where it lies from now on.
    pub(super) fn keep_writes_from(&mut self, names: Names) {
        if !self.placed { return; }
        let mut any = false;
        for p in self.places.iter_mut().filter(|p| p.writes && names.is_none_or(|names| names.contains(&p.name))) {
            p.writes = false;
            any = true;
        }
        if any { changed(); }
    }

    /// The address of the plain value at `pos`, the field whose name has the hash `name`, and whether compiled code may
    /// also replace it there. That holds while no change is counted. None where it does not say what a read gives.
    pub(super) fn place(&mut self, pos: usize, name: u64) -> Option<(u64, bool)> {
        if self.weak != 0 || self.scope || self.separate || self.opaque || self.flags & BOXED != 0 || !self.keys.is_nil()
            || !self.properties.is_nil() || self.declared.is_some() || !self.is_named(pos, name) { return None; }
        let at = core::ptr::from_mut(self.plain_mut(pos)?) as usize;
        let relied = self.flags & WATCHED != 0 || self.awaited;
        let writes = self.flags & READONLY == 0 && !self.frozen()
            && !(relied && self.relied.as_ref().is_none_or(|known| known.binary_search(&name).is_ok()));
        if let Some(p) = if self.placed { self.places.iter_mut().find(|p| p.pos == pos) } else { None } {
            p.writes |= writes;
            return Some((at as u64, writes));
        }
        if self.places.len() >= MOST_PLACES || self.places.try_reserve(1).is_err() { return None; }
        self.places.push(Place { at, pos, name, writes });
        self.placed = true;
        // Compiled code adds no field itself to a table that has more than those.
        self.expose();
        Some((at as u64, writes))
    }

    /// Count a change when one of the places is no longer what it was.
    pub(super) fn check_places(&mut self) {
        let open = self.flags & READONLY == 0 && !self.frozen();
        let holds = self.weak == 0 && self.places.iter().all(|p| {
            self.plain_value(p.pos, None).is_some_and(|v| core::ptr::from_ref(v) as usize == p.at)
                && self.is_named(p.pos, p.name) && (open || !p.writes)
        });
        if holds { return; }
        self.placed = false;
        self.places = Vec::new();
        changed();
    }

    /// Whether the key at `pos` has the hash `name`, for a field in a slot that of a shape that grows.
    fn is_named(&self, pos: usize, name: u64) -> bool {
        let fixed = self.count();
        let known = if pos < fixed {
            self.fixed.as_ref().and_then(|f| f.shape.grown.as_ref()?.0.get(pos).copied())
        } else {
            self.map.get(pos - fixed).map(|e| e.hash)
        };
        known.is_some_and(|known| OrderedMap::<Value, Prop>::same_hash(known, name))
    }

    fn plain_mut(&mut self, pos: usize) -> Option<&mut Value> {
        let fixed = self.count();
        if pos < fixed { return self.fixed.as_mut()?.slots.get_mut(pos).filter(|v| v.tag() != abi::HOLE); }
        match self.map.val_mut(pos - fixed)? { Prop::Plain(v) => Some(v), _ => None }
    }

    /// Let a change of the entry whose key has the hash `name` count from now on. See [`Table::awaited`].
    pub(super) fn wait_for(&mut self, name: u64) {
        if !self.awaited && self.flags & WATCHED == 0 { self.relied = Some(Vec::new()); }
        self.awaited = true;
        self.rely(&[name]);
    }

    pub(super) fn waits_for(&self, name: u64) -> bool {
        self.awaited && self.relied.as_ref().is_none_or(|names| names.binary_search(&name).is_ok())
    }

    /// The hooks this table is known not to hold as own fields, one bit each.
    pub(super) fn lacks(&self) -> u64 {
        let own = if self.absent_at.get() == self.direct.shape { self.absent.get() } else { 0 };
        own | self.named_by().map_or(0, |f| f.shape.lacks.get())
    }

    /// The fields, when the names of a shape that grows are all that the table has.
    fn named_by(&self) -> Option<&Fixed> { self.fixed.as_ref().filter(|f| self.map.is_empty() && f.shape.grows()) }

    pub(super) fn note_lack(&self, bit: u64) {
        // A name whose field is gone is still one of the shape.
        let all = |f: &&Fixed| f.slots.len() == f.shape.names.len() && f.slots.iter().all(|v| v.tag() != abi::HOLE);
        if let Some(f) = self.named_by().filter(all) { f.shape.lacks.set(f.shape.lacks.get() | bit); }
        self.absent.set(self.lacks() | bit);
        self.absent_at.set(self.direct.shape);
    }

    /// [`Table::expose`] for what [`Context::fielded_table`] made and only got its fields and prototype since: the
    /// same description, without a look at what such a table cannot have.
    pub(super) fn expose_new(&mut self) -> u64 {
        let plain = self.kind == abi::OBJECT && self.flags == 0;
        if self.kind == abi::LIST && self.flags == 0 && cfg!(target_pointer_width = "64") {
            if let Some((shape, slots)) = self.slot_view() {
                let (n, count) = element_bounds(self.items.len(), true, true);
                self.view = VIEW_PLAIN | VIEW_WRITES | VIEW_COUNTS;
                self.direct = abi::Direct {
                    data: self.items.as_ptr() as usize as u64,
                    readable: n, writable: n, count,
                    shape, slots, writes: slots, proto: proto_key(&Value::NIL),
                    ..abi::Direct::default()
                };
                return core::ptr::from_ref(&self.direct) as usize as u64;
            }
        }
        let growth = match self.fixed.as_mut().filter(|f| plain && f.shape.grows() && f.slots.len() == f.shape.names.len()) {
            Some(f) => {
                let slots = f.slots.as_ptr() as usize as u64;
                let open = cfg!(target_pointer_width = "64");
                (f.shape.address(), slots, if open { core::ptr::from_mut(f) as usize as u64 } else { 0 }, if open { f.slots.capacity() as u64 } else { 0 })
            }
            None => return self.expose(),
        };
        let (shape, slots, grown, field_room) = growth;
        self.view = VIEW_WRITES;
        self.direct = abi::Direct {
            data: self.items.as_ptr() as usize as u64,
            shape, slots, writes: slots, proto: proto_key(&self.proto), grown, field_room,
            ..abi::Direct::default()
        };
        core::ptr::from_ref(&self.direct) as usize as u64
    }

    /// [`Table::expose`] for a new map or set without entries whose fields lie apart, with the token that says that it
    /// has no name of the library.
    pub(super) fn expose_collection(&mut self, token: u32) -> u64 {
        if self.counted { return self.expose(); }
        let (n, count) = element_bounds(0, self.kind == abi::MAP, false);
        self.view = VIEW_WRITES | if self.kind == abi::MAP { VIEW_PLAIN } else { 0 };
        self.direct = abi::Direct {
            data: self.items.as_ptr() as usize as u64,
            readable: n, writable: n, count,
            own_native: token,
            shape: abi::library_shape(self.kind, true, false),
            proto: proto_key(&Value::NIL),
            ..abi::Direct::default()
        };
        #[cfg(not(target_pointer_width = "64"))]
        let _ = token;
        core::ptr::from_ref(&self.direct) as usize as u64
    }

    /// Fill the slots of a new table that has room for all of `values`.
    pub(super) fn fill(&mut self, values: impl Iterator<Item = Value>) {
        if let Some(f) = &mut self.fixed { values.for_each(|v| f.slots.push(v)); }
    }

    /// [`Table::fill`] for a table all of whose slots get a value.
    pub(super) fn fill_all<const N: usize>(&mut self, values: [Value; N]) {
        if let Some(f) = &mut self.fixed { f.slots.append_all(values); }
    }

    /// What [`abi::Direct::grown`] and [`abi::Direct::field_room`] say.
    fn growth(&mut self) -> (u64, u64) {
        let open = cfg!(target_pointer_width = "64") && self.kind == abi::OBJECT && !self.scope && self.only_fields();
        match self.fixed.as_mut().filter(|f| open && f.shape.grows()) {
            Some(f) => (core::ptr::from_mut(f) as usize as u64, f.slots.capacity() as u64),
            None => (0, 0),
        }
    }

    /// Whether [`abi::Direct::grown`] is right about the table.
    pub(super) fn view_holds(&self) -> bool { self.direct.grown == 0 || self.only_fields() }

    /// Whether the table owns no more than its prototype and its fields.
    pub(super) fn only_fields(&self) -> bool {
        self.flags == 0 && self.items.capacity() == 0 && self.map.0.is_none() && self.rest.0.is_none()
    }

    /// The fields and the prototype, null for none, of an object that owns nothing else and has its fields in its
    /// slot. `shape` is the [`abi::RECORD_SHAPE`] of the object.
    #[inline(always)]
    pub(super) fn record(&self, shape: u64) -> Option<(&[Value], Handle)> {
        let Some(fixed) = self.fixed.as_ref().filter(|_| shape != 0 && self.direct.grown != 0) else { return None };
        debug_assert!(self.only_fields() && self.direct.shape == shape && self.direct.proto == proto_key(&self.proto));
        let proto = if self.direct.proto > abi::NO_METHODS { self.direct.proto as usize as Handle } else { core::ptr::null() };
        Some((&fixed.slots, proto))
    }

    /// What [`abi::RECORD_SHAPE`] says for the table as it was described last.
    #[inline]
    pub(super) fn record_shape(&self) -> u64 {
        // The fields of a list are behind its elements.
        match &self.fixed { Some(f) if f.slots.lie_in_place() && self.kind != abi::LIST => self.direct.shape, _ => 0 }
    }

    #[cfg(test)]
    pub(super) fn exposed_items(&self) -> (u64, u32) { (self.direct.data, self.direct.readable) }

    /// How many elements compiled code reads and writes, and whether it changes their number.
    #[cfg(test)]
    pub(super) fn exposed_bounds(&self) -> (u32, u32, bool) { (self.direct.readable, self.direct.writable, self.direct.length != 0) }

    /// Describe the elements to compiled code, after any change. Returns the address.
    #[inline]
    pub(super) fn expose(&mut self) -> u64 {
        if self.view & plain::UNSEEN != 0 { return 0; }
        let listed = matches!(self.kind, abi::LIST | abi::TUPLE);
        // The elements of a value type are positional, as those of a tuple.
        let plain = (listed || matches!(self.kind, abi::MAP | abi::VALUE)) && self.proto.is_nil() && self.linear.is_empty();
        let counts = plain && !self.opaque && (listed || self.counted && self.kind == abi::MAP);
        let (n, count) = element_bounds(self.items.len(), plain, counts);
        let (slots, fields) = match &self.fixed {
            Some(f) if self.items.is_empty() && !f.shape.grows() => ((f.slots.as_ptr() as usize as u64, u16::try_from(f.slots.len()).unwrap_or(0)), true),
            _ => ((self.items.as_ptr() as usize as u64, 0), false),
        };
        let (grown, field_room) = self.growth();
        let shaped = self.slot_view().unwrap_or((0, 0));
        let alone = shaped.0 != 0 && self.map.is_empty() && self.hidden.is_empty() && self.linear.is_empty();
        let library = !fielded(self.kind) && self.properties.is_nil() && self.fixed.is_none() && self.proto.is_nil() && self.hidden.is_empty() && self.linear.is_empty();
        // A direct store cannot notify watchers, invalidate scope
        // records, or maintain a weak or custom-key table.
        let borrows = self.items.borrows();
        let editable = !self.scope && self.keys.is_nil() && self.weak == 0 && self.replaceable() && !borrows;
        let appends = editable && self.appends && counts && self.map.is_empty() && self.fixed.is_none() && self.hidden.is_empty();
        // A field of a value type may keep its kind of number when stored, which only the runtime does.
        let writes = editable && !matches!(self.kind, abi::TUPLE | abi::VALUE);
        self.view = [(plain, VIEW_PLAIN), (writes, VIEW_WRITES), (counts, VIEW_COUNTS), (appends, VIEW_APPENDS), (fields, VIEW_SLOTS), (borrows, VIEW_BORROWS)]
            .iter().fold(0, |bits, &(on, bit)| if on { bits | bit } else { bits });
        // A list may replace existing owned words and push by method.
        // Leave room zero so indexed assignment cannot extend it here.
        let list = cfg!(target_pointer_width = "64") && library && self.kind == abi::LIST && counts
            && self.map.is_empty() && editable;
        let length = if appends { self.items.length_address() }
            else if list { core::ptr::from_mut(&mut self.items) as usize as u64 }
            else { 0 };
        self.direct = abi::Direct {
            data: slots.0,
            readable: n,
            writable: if writes { n } else { 0 },
            count,
            room: if appends { u32::try_from(self.items.capacity()).map_or(u32::MAX - 1, |c| c.min(u32::MAX - 1)) } else { 0 },
            length,
            fields: slots.1,
            stores: if self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.scope { slots.1 } else { 0 },
            // A full refresh follows any change to a table's named entries.
            own_native: 0,
            shape: if library { abi::library_shape(self.kind, self.map.is_empty(), self.frozen()) } else { shaped.0 },
            slots: shaped.1,
            writes: if self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.scope { shaped.1 } else { 0 },
            proto: if alone { proto_key(&self.proto) } else if library { proto_key(&Value::NIL) } else { 0 },
            grown,
            field_room,
        };
        core::ptr::from_ref(&self.direct) as usize as u64
    }

    /// Describe the fields of an object to compiled code after one more name was added to the shape
    /// it grows: nothing else of what [`Table::expose`] found changed.
    pub(super) fn expose_fields(&mut self) {
        let grown = self.slot_view().filter(|_| self.kind == abi::OBJECT);
        let Some((shape, slots)) = grown else { self.expose(); return };
        let alone = self.map.is_empty() && self.hidden.is_empty() && self.linear.is_empty();
        let open = self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.scope;
        let proto = if alone { proto_key(&self.proto) } else { 0 };
        let growth = self.growth();
        let d = &mut self.direct;
        #[cfg(target_pointer_width = "64")]
        { d.own_native = 0; }
        d.shape = shape;
        d.slots = slots;
        d.writes = if open { slots } else { 0 };
        d.proto = proto;
        (d.grown, d.field_room) = growth;
    }

    /// Whether the elements are borrowed and were not when they were described last, the other way around, or are
    /// borrowed ones that were moved.
    pub(super) fn stale(&self) -> bool {
        let borrows = self.items.borrows();
        (self.view & VIEW_BORROWS != 0) != borrows || borrows && self.direct.data != self.items.as_ptr() as usize as u64
    }

    /// Describe the elements to compiled code after a change to them alone: what decides how they
    /// are described stays as [`Table::expose`] found it.
    pub(super) fn expose_items(&mut self) {
        if self.view & plain::UNSEEN != 0 { return; }
        if self.view & VIEW_SLOTS != 0 || self.stale() {
            self.expose();
            return;
        }
        let (n, count) = element_bounds(self.items.len(), self.view & VIEW_PLAIN != 0, self.view & VIEW_COUNTS != 0);
        let room = u32::try_from(self.items.capacity()).map_or(u32::MAX - 1, |c| c.min(u32::MAX - 1));
        let d = &mut self.direct;
        #[cfg(target_pointer_width = "64")]
        { d.own_native = 0; }
        d.data = self.items.as_ptr() as usize as u64;
        d.readable = n;
        d.writable = if self.view & VIEW_WRITES != 0 { n } else { 0 };
        d.count = count;
        d.room = if self.view & VIEW_APPENDS != 0 { room } else { 0 };
        if d.grown != 0 { (self.direct.grown, self.direct.field_room) = self.growth(); }
    }

    /// A named index can only use a shape while ordinary key semantics
    /// apply. Both a complete refresh and a one-field growth must revoke
    /// the exposed shape if the table has acquired another key policy.
    fn slot_view(&self) -> Option<(u64, u64)> {
        if self.flags & BOXED != 0 || !self.keys.is_nil() { return None; }
        let f = self.fixed.as_ref()?;
        if !f.shape.lasting() || f.slots.len() != f.shape.names.len() { return None; }
        Some((f.shape.address(), f.slots.as_ptr() as usize as u64))
    }

    /// The layout the instances of this class get, or the layout of this instance.
    pub(super) fn shape(&self) -> Option<Rc<Shape>> { self.fixed.as_ref().filter(|f| !f.shape.grows()).map(|f| f.shape.share()) }

    /// The layout of this table when it is an instance with its slots.
    pub(super) fn instance_shape(&self) -> Option<Rc<Shape>> {
        self.fixed.as_ref().filter(|f| self.kind != abi::CLASS && !f.shape.grows() && f.slots.len() == f.shape.names.len()).map(|f| f.shape.share())
    }

    /// The shape the field at `pos` has its slot in, as compiled code sees it in [`abi::Direct`].
    pub(super) fn shape_at(&self, pos: usize) -> Option<u64> {
        let f = self.fixed.as_ref().filter(|f| f.shape.lasting() && pos < f.slots.len() && f.slots.len() == f.shape.names.len())?;
        Some(f.shape.address())
    }

    /// Whether no key but the positions of the elements finds an entry of this table.
    pub(super) fn keyless(&self) -> bool { self.map.is_empty() && self.fixed.is_none() }

    /// Whether this table keeps its fields in slots of a shape it grows.
    fn grown(&self) -> bool { self.fixed.as_ref().is_some_and(|f| f.shape.grows()) }

    /// Whether the shape compiled code sees names every own field of this table.
    pub(super) fn shaped_alone(&self) -> bool { self.direct.proto != 0 }

    /// Store the new plain field `key`, a name of the program of hash `hash`, in one more slot, when
    /// this table grows its shape and may. Gives the value back otherwise.
    pub(super) fn grow(&mut self, key: &Value, hash: u64, value: Value) -> Result<(), Value> {
        let fits = self.map.is_empty() && self.hidden.is_empty() && self.weak == 0 && self.keys.is_nil()
            && value.tag() != abi::HOLE && key.is_text();
        let Some(f) = self.fixed.as_mut().filter(|f| fits && f.shape.grown.as_ref().is_some_and(|g| g.1 == self.kind)) else { return Err(value) };
        let Some(next) = f.shape.share().with(key, hash) else { return Err(value) };
        self.unnamed = false;
        f.append(&next, value).map(drop)
    }

    /// Move the fields of a grown shape to the hashed part, in slot order, which keeps the positions
    /// and cursors of every entry. False when memory ran out.
    pub(super) fn dictionary(&mut self) -> bool {
        if !self.grown() { return true; }
        let count = self.count();
        if !self.map.try_reserve(count) { return false; }
        let Some(f) = self.fixed.take() else { return true };
        let hashes = f.shape.grown.as_ref().map(|g| &g.0[..]).unwrap_or_default();
        for ((name, value), hash) in f.shape.names.iter().zip(f.slots.into_vec()).zip(hashes) {
            self.map.insert_new(*hash, name.clone(), Prop::Plain(value));
        }
        true
    }

    /// Make the keys or values of this table weak, or neither. False when memory ran out.
    pub(super) fn set_weak(&mut self, bits: u8) -> bool {
        if bits != 0 && !self.dictionary() { return false; }
        if self.weak != bits { self.items.settle(); self.weak = bits; }
        true
    }

    /// Replace the fixed part: a class with a shape and no slots, or an instance with its slots.
    pub(super) fn use_fixed(&mut self, fixed: Fixed) {
        self.unnamed = false;
        match &mut self.fixed {
            // Fields that the slot of the object has room for go there.
            Some(own) if own.slots.lie_in_place() && fixed.slots.len() <= own.slots.capacity() => {
                own.slots.empty();
                own.shape = fixed.shape;
                for value in fixed.slots.into_vec() { own.slots.push(value); }
            }
            own => *own = Some(fixed),
        }
    }

    /// The address of a lasting shape, its names and the slots holding them, when every name of the
    /// shape has its slot: every table of that shape holds those fields in the same slots.
    pub(super) fn fixed_fields(&self) -> Option<(u64, &[Value], &[Value])> {
        let f = self.fixed.as_ref().filter(|f| f.shape.lasting() && f.slots.len() == f.shape.names.len())?;
        Some((f.shape.address(), &f.shape.names, &f.slots))
    }

    fn count(&self) -> usize { self.fixed.as_ref().map_or(0, |f| f.slots.len()) }

    /// The value in a slot, when it is set and belongs to the field `name`.
    pub(super) fn slot(&self, slot: usize, name: &Value) -> Option<Value> {
        if slot >= self.count() { return None; }
        self.plain_at(slot, name)
    }

    /// Replace the value of a slot that belongs to the field `name`. Gives the value back when the
    /// table refuses, and otherwise what was there.
    pub(super) fn set_slot(&mut self, slot: usize, name: &Value, value: Value) -> Result<Value, Value> {
        if self.flags & (READONLY | CLOSED) != 0 || slot >= self.count() { return Err(value); }
        // A missing fixed slot may have a setter in the hashed part.
        self.replace_slot(slot, name, value)
    }

    /// What the layout of this instance declares about its field at `slot`, when it declares anything.
    pub(super) fn declared_at(&self, slot: usize) -> Option<&Declared> {
        // A value type keeps the fields of its layout as elements.
        let f = self.fixed.as_ref().filter(|f| self.kind == abi::VALUE || f.slots.len() == f.shape.declared.len())?;
        f.shape.declared.get(slot).filter(|d| !matches!(d, Declared::Any))
    }

    /// [`Table::declared_at`] of the field `same` finds.
    pub(super) fn declared_named(&self, same: impl FnMut(&Value) -> bool) -> Option<&Declared> {
        let f = self.fixed.as_ref().filter(|f| !f.shape.declared.is_empty())?;
        self.declared_at(f.shape.names.iter().position(same)?)
    }

    /// The position of the fixed field a key of hash `hash` names, whether it is set or not.
    fn slot_named(&self, hash: u64, same: &mut impl FnMut(&Value) -> bool) -> Option<usize> {
        let f = self.fixed.as_ref()?;
        f.shape.names.iter().enumerate().position(|(i, n)| f.shape.may_be(i, hash) && same(n))
    }

    /// A primitive wrapper, with no materialized entries for the units of a text.
    pub(in crate::managed::dynamic) fn wrapper(proto: Value, value: Value) -> Self {
        let mut table = Self::new(abi::OBJECT);
        table.proto = proto;
        table.flags |= BOXED;
        table.properties = value;
        table
    }

    /// The primitive that a wrapper is made for.
    pub(in crate::managed::dynamic) fn wrapped(&self) -> Option<&Value> {
        (self.flags & BOXED != 0 && self.kind == abi::OBJECT && !self.properties.is_nil()).then(|| &self.properties)
    }

    #[inline]
    pub(in crate::managed::dynamic) fn text_elements(&self) -> Option<&Value> {
        self.wrapped().filter(|v| super::library::is_plain_text(v))
    }

    /// Once closed, a wrapper with only internal slots and its fixed text
    /// properties has no configurable or writable own property left.
    pub(in crate::managed::dynamic) fn fixed_text_only(&self) -> bool {
        self.flags & CLOSED != 0 && self.text_elements().is_some() && self.every_key().all(|key| {
            if let Some(short) = Short::of(key.word()) { return short.bytes().first() == Some(&0); }
            key.with_text(|t| !t.symbol && t.buffer.try_flatten() && t.bytes().first() == Some(&0)) == Some(true)
        })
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
        let mut rest = self.rest.clone();
        if let Some(rest) = &mut rest.0 { (rest.opaque, rest.guard, rest.declared) = (false, (0, 0), None); }
        Self {
            kind: self.kind, items: self.items.clone(), map: self.map.clone(), proto: self.proto.clone(),
            rest, counted: self.counted, appends: self.appends, separate: self.separate, scope: false, view: 0,
            flags: if self.frozen() { self.flags & !(READONLY | SEALED | CLOSED) } else { self.flags }, awaited: false, unnamed: false, placed: false, looked: 0, absent: core::cell::Cell::new(0), absent_at: core::cell::Cell::new(0), made: core::cell::Cell::new(u32::MAX), fixed: self.fixed.clone(), direct: abi::Direct::default(),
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
        let fixed = self.fixed.as_ref().map_or(&[][..], |f| &f.slots[..]);
        let owned = self.items.owned();
        let values = owned.iter().chain(fixed);
        let rest = self.rest.0.iter()
            .flat_map(|r| [&r.name, &r.meta, &r.keys, &r.properties].into_iter().chain(&r.linear).chain(&r.hidden)
                .chain(r.declared.iter().flat_map(|d| d.members.iter().flat_map(|m| [&m.name, &m.owner]))));
        let attributes = core::iter::once(&self.proto).chain(rest);
        // Keep ordinary records and dense arrays on the same strong-edge
        // traversal as functions. In particular a resumed slice still
        // counts scalar positions, even though only references are marked.
        // Per-program builds use the general traversal below for both
        // layouts, keeping just one copy of the attribute iterator.
        #[cfg(not(feature = "aot-specialize"))]
        if self.weak == 0 && self.map.is_empty() {
            return super::trace(values.chain(attributes), from, limit, visitor);
        }
        let edges = values.map(move |v| if weak_values { Edge::Weak(v) } else { Edge::Strong(v) })
            .chain(attributes.map(Edge::Strong))
            .chain(self.map.iter().flat_map(move |e| {
                let key = if weak_keys { Edge::Weak(&e.key) } else { Edge::Strong(&e.key) };
                let guard = (weak_keys && !weak_values).then_some(&e.key);
                core::iter::once(key).chain(e.val.edges().map(move |v| match (weak_values, guard) {
                    (true, _) => Edge::Weak(v),
                    (false, Some(g)) => Edge::Guarded(v, g),
                    (false, None) => Edge::Strong(v),
                }))
            }));
        crate::collect::trace_slice(edges, from, limit, |edge| match edge {
            Edge::Strong(v) => if let Some(t) = v.payload() { visitor.strong(t); },
            Edge::Weak(v) => if let Some(t) = v.payload() { visitor.weak(t); },
            Edge::Guarded(v, guard) => match (v.payload(), guard.payload()) {
                (Some(t), Some(g)) => visitor.guarded(t, g),
                (Some(t), None) => visitor.strong(t),
                _ => {}
            },
        })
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
            let set = f.shape.find_slot(&f.slots, hash, &mut same);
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
            // Hidden names are matched by identity, including in an active
            // enumeration. Keep that identity when a constant hits the slot.
            if k.is_text() && !k.same(text) && !self.rest.hidden.iter().any(|name| name.same(k)) {
                *k = text.clone();
            }
        }
    }

    /// The plain value of the live entry at `pos` of the hashed part, behind the fixed slots,
    /// whose key is `key`.
    pub(super) fn plain_entry_at(&self, pos: usize, key: &Value) -> Option<&Value> {
        if pos < self.count() { return None; }
        self.plain_value(pos, Some(key))
    }

    /// Whether a store may replace the value of an entry in place, with no hook to tell.
    pub(super) fn replaceable(&self) -> bool {
        self.flags & (READONLY | CLOSED | WATCHED) == 0 && !self.frozen()
    }

    /// Replace the plain value of the field [`Table::plain_at`] finds by `value`, which
    /// changes that value alone, where the table is [`Table::replaceable`]. Gives back the value it
    /// replaced, else `value`.
    pub(super) fn replace_plain_at(&mut self, pos: usize, key: &Value, value: Value) -> Result<Value, Value> {
        if !self.replaceable() || value.tag() == abi::HOLE { return Err(value); }
        let old = self.replace_at(pos, key, value)?;
        if self.scope && old.tag() == abi::REF { self.check_declared(); }
        Ok(old)
    }

    pub(super) fn plain_at(&self, pos: usize, key: &Value) -> Option<Value> {
        self.plain_value(pos, Some(key)).cloned()
    }

    /// The caller either checks the exact key here, or has just located
    /// the property with the table's own key comparison.
    pub(super) fn plain_value(&self, pos: usize, key: Option<&Value>) -> Option<&Value> {
        let fixed = self.count();
        if pos < fixed {
            let f = self.fixed.as_ref()?;
            return f.shape.plain_slot(&f.slots, pos, key);
        }
        let entry = self.map.get(pos - fixed)?;
        if key.is_some_and(|k| !entry.key.same(k)) { return None; }
        match &entry.val { Prop::Plain(v) => Some(v), _ => None }
    }

    fn replace_slot(&mut self, slot: usize, key: &Value, value: Value) -> Result<Value, Value> {
        match self.fixed.as_mut() {
            Some(f) if f.slots[slot].tag() != abi::HOLE && f.shape.names[slot].same(key) => Ok(core::mem::replace(&mut f.slots[slot], value)),
            _ => Err(value),
        }
    }

    /// Replace the plain value of the entry at `pos` when its key is the very object `key`.
    /// Returns the old value, or the new one when that entry is another or declares what it holds.
    pub(super) fn replace_at(&mut self, pos: usize, key: &Value, value: Value) -> Result<Value, Value> {
        let fixed = self.count();
        if pos < fixed {
            return if self.declared_at(pos).is_some() { Err(value) } else { self.replace_slot(pos, key, value) };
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
    pub(super) fn put(&mut self, hash: u64, key: &Value, value: Prop, same: impl FnMut(&Value) -> bool) -> Old {
        self.put_checked(hash, key, value, same, false)
    }

    /// With plain assignment an accessor sends the caller back to the full store.
    fn put_checked(&mut self, hash: u64, key: &Value, value: Prop, mut same: impl FnMut(&Value) -> bool, plain: bool) -> Old {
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
        let vacant = match self.map.map().find_or_vacant(hash, same) {
            Ok(p) => {
                let Some(slot) = self.map.val_mut(p) else { return Old::Full };
                if plain && !matches!(slot, Prop::Plain(_)) { return Old::Full; }
                return Old::Prop(core::mem::replace(slot, value));
            }
            Err(vacant) => vacant,
        };
        if !self.map.try_reserve(1) { return Old::Full; }
        // The key can be the object of this table, which is borrowed.
        let named = matches!(key.tag(), abi::TEXT | abi::SHORT)
            || key.payload().is_some_and(|p| p.try_borrow().is_ok_and(|p| matches!(p.kind, Kind::Text(_))));
        if named { self.unnamed = false; }
        self.map.map().insert_vacant(vacant, hash, key.clone(), value);
        match displaced { Some(old) => Old::Prop(Prop::Plain(old)), None => Old::Nothing }
    }

    pub(super) fn take(&mut self, hash: u64, mut same: impl FnMut(&Value) -> bool) -> Option<crate::table::Entry<Value, Prop>> {
        if self.grown() {
            let at = self.find(hash, &mut same)?;
            // The fields after it move down. A walk over the fields follows that by [`Table::goes_on`]: only
            // objects have none that counts on positions.
            if self.kind == abi::OBJECT && self.map.is_empty() {
                let f = self.fixed.as_mut()?;
                if let Some(rest) = f.shape.without(at) {
                    let key = f.shape.names[at].clone();
                    let val = Prop::Plain(f.slots.remove(at));
                    if rest.names.is_empty() { self.fixed = None; } else { f.shape = Held::of(&rest); }
                    return Some(crate::table::Entry { hash, key, val });
                }
            }
            if !self.dictionary() { return None; }
        }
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

    /// Whether enumeration skips the entry that `same` accepts.
    pub(super) fn hides(&self, hash: u64, same: impl FnMut(&Value) -> bool) -> bool {
        !self.hidden.is_empty() && self.map.find(hash, same).and_then(|at| self.map.get(at)).is_some_and(|e| self.is_hidden(&e.key))
    }

    /// Whether enumeration skips all that the table has.
    pub(super) fn shows_nothing(&self) -> bool {
        self.fixed.is_none() && self.items.is_empty() && self.keys.is_nil() && self.weak == 0 && self.flags & BOXED == 0
            && !self.separate && self.properties.is_nil() && self.map.len() == self.hidden.len()
    }

    fn is_hidden(&self, key: &Value) -> bool { !self.hidden.is_empty() && self.hidden.iter().any(|k| k.same(key)) }

    /// An insertion takes the place of the entry removed last.
    pub(super) fn reuse_entries(&mut self) { self.map.set_reuse(true) }
    pub(super) fn reserve_entries(&mut self, n: usize) -> bool { self.map.try_reserve(n) }

    /// Whether this is a map or set whose fields lie apart, and has none and inherits none.
    pub(super) fn entries_alone(&self) -> bool {
        self.separate && self.properties.is_nil() && self.proto.is_nil() && self.linear.is_empty()
    }

    /// The entries of a map or set in their order, when all of them are hashed and none is hidden.
    pub(super) fn plain_entries(&self) -> Option<impl Iterator<Item = (&Value, &Prop)>> {
        let plain = matches!(self.kind, abi::MAP | abi::SET) && self.items.is_empty() && self.fixed.is_none() && self.hidden.is_empty();
        plain.then(|| self.map.iter().map(|e| (&e.key, &e.val)))
    }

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

    /// What a walk over the entries has to remember of this table for [`Table::goes_on`]: the shape of an object,
    /// or how many entries a map or set has when `counts` that must stay as it is. `usize::MAX` for nothing.
    pub(super) fn walked(&self, counts: bool) -> usize {
        match self.kind {
            abi::MAP | abi::SET if counts => self.items.len() + self.entries(),
            abi::OBJECT => self.fixed.as_ref().filter(|f| f.shape.grows() && f.shape.lasting()).map_or(usize::MAX, |f| f.shape.address() as usize),
            _ => usize::MAX,
        }
    }

    /// Whether a walk that remembers `seen` can go on, which it does at `cursor`. That moves when the object has
    /// other fields now: to after those that were visited and are still in front.
    pub(super) fn goes_on(&self, seen: &mut usize, cursor: &mut u64) -> bool {
        if self.kind != abi::OBJECT { return *seen == usize::MAX || *seen == self.walked(true); }
        let now = self.walked(false);
        if now == *seen { return true; }
        if *seen != usize::MAX {
            let old = bare::lasting(*seen as u64);
            let mut visited = old.names[..old.names.len().min(*cursor as usize)].iter();
            let (mut next, mut at) = (0, 0);
            while self.entry_at(&mut next).is_some_and(|(key, _)| visited.any(|name| name.same(&key))) { at = next; }
            *cursor = at;
        }
        *seen = now;
        true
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

    fn reserve_item(&mut self, pos: usize) -> bool {
        let Some(gap) = pos.checked_sub(self.items.len()) else { return true };
        gap <= MAX_GAP && self.items.try_reserve(gap + 1).is_ok()
    }

    /// Store the element at `pos` of a sequence. Past the end, a `sparse` one
    /// grows and fills the gap with holes.
    pub(super) fn item_place(&mut self, pos: usize, value: Value, sparse: bool) -> Placed {
        let len = self.items.len();
        if pos < len { return Placed::Done(self.items.replace(pos, value)); }
        if !sparse { return Placed::Bounds(value); }
        let gap = pos - len;
        if !self.reserve_item(pos) { return Placed::Full; }
        if gap != 0 { self.items.extend((0..gap).map(|_| Value::HOLE)); }
        self.items.push(value);
        Placed::Done(Value::NIL)
    }

    /// Store `value` under the one-based `key` of an array part.
    pub(super) fn array_place(&mut self, key: i64, value: Value, removes: bool) -> Placed {
        let len = self.items.len();
        let Ok(slot) = usize::try_from(key.wrapping_sub(1)) else { return Placed::Elsewhere(value) };
        if slot < len {
            if !removes { return Placed::Done(self.items.replace(slot, value)); }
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

/// A string name that an object can expose in a list of names. Symbols have
/// their own enumeration and a leading NUL reserves a slot for the library.
pub(in crate::managed::dynamic) fn public_name(text: &Text) -> bool {
    !text.symbol && text.bytes().first() != Some(&0)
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
        #[cfg(feature = "aot-bigint")]
        abi::BIG_UINT => Some(abi::ON_BIGINT),
        abi::REF => {
            let guard = v.payload()?.try_borrow().ok()?;
            Some(match &guard.kind {
                Kind::Text(_) => abi::ON_TEXT,
                Kind::Dynamic(Object::Bare(_)) => abi::ON_OBJECT,
                Kind::Dynamic(Object::List(_)) => if abi::library_kind(guard.shape) == abi::LIST { abi::ON_LIST } else { abi::ON_TUPLE },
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
                Kind::Dynamic(Object::Bytes(_) | Object::Backing(_) | Object::Frozen(_)) => abi::ON_BUFFER,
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

    use crate::managed::dynamic::image::tests::with_module;

    struct Seen(Vec<(u8, usize, usize)>);
    impl Visitor<Payload> for Seen {
        fn strong(&mut self, t: &GcBox<Payload>) { self.0.push((b'S', t as *const _ as usize, 0)); }
        fn weak(&mut self, t: &GcBox<Payload>) { self.0.push((b'W', t as *const _ as usize, 0)); }
        fn guarded(&mut self, t: &GcBox<Payload>, g: &GcBox<Payload>) {
            self.0.push((b'G', t as *const _ as usize, g as *const _ as usize));
        }
        fn reach(&mut self, _: &GcBox<Payload>) { panic!("table edges are counted"); }
    }

    #[test]
    fn a_large_snapshot_resumes_at_either_half_of_a_pair() {
        with_module(|ctx| {
            let key = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let value = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let targets = [&key, &value].map(|v| v.payload().unwrap() as *const _ as usize);
            let mut cursor = Cursor::Pairs { items: alloc::vec![(key, value); 200_000], next: 0 };
            let mut seen = Seen(Vec::new());
            let mut from = 0;
            loop {
                let resume = cursor.trace(from, 31, &mut seen);
                let end = (from + 31).min(400_000);
                assert_eq!(seen.0.len(), end - from);
                for (i, &edge) in seen.0.iter().enumerate() {
                    assert_eq!(edge, (b'S', targets[(from + i) % 2], 0));
                }
                seen.0.clear();
                assert_eq!(resume, (end < 400_000).then_some(end));
                if resume.is_none() { break; }
                from = end;
            }
            // A cursor can be consumed or replaced between slices.
            if let Cursor::Pairs { items, .. } = &mut cursor { items.truncate(1); }
            assert_eq!(cursor.trace(1, 0, &mut seen), Some(1));
            assert_eq!(cursor.trace(from, 31, &mut seen), None);
            assert!(seen.0.is_empty());
        });
    }

    #[test]
    fn payload_tracing_keeps_the_weak_key_as_guard_across_slices() {
        with_module(|ctx| {
            let node = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (key, value) = (node(), node());
            let mut table = Table::new(abi::MAP);
            assert!(matches!(table.put(11, &key, Prop::Plain(value.clone()), |_| false), Old::Nothing));
            table.weak = WEAK_KEYS;
            let root = ctx.new_table(table).unwrap();
            let payload = root.payload().unwrap().borrow();
            let address = |v: &Value| v.payload().unwrap() as *const _ as usize;
            let mut whole = Seen(Vec::new());
            assert_eq!(crate::heap::GcPayload::trace(&*payload, 0, usize::MAX, &mut whole), None);
            assert_eq!(whole.0, [(b'W', address(&key), 0), (b'G', address(&value), address(&key))]);
            let mut slices = Seen(Vec::new());
            let mut from = 0;
            while let Some(next) = crate::heap::GcPayload::trace(&*payload, from, 1, &mut slices) {
                assert_eq!(next, from + 1);
                from = next;
            }
            assert_eq!(slices.0, whole.0);
        });
    }

    #[test]
    fn full_and_resumed_table_traces_visit_the_same_edges() {
        with_module(|ctx| {
            // Inline and reference-counted text buffers are not GC
            // payloads. Each expected edge must have a distinct GC box.
            let node = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            // The declaration still owns the original function after the program replaced it.
            let (watched, original) = (node(), node());
            ctx.raw_set(&watched, Value::int(1), original.clone()).unwrap();
            ctx.watch_member(&watched, &Value::int(1)).unwrap();
            ctx.raw_set(&watched, Value::int(1), Value::NIL).unwrap();
            let mut seen = Seen(Vec::new());
            watched.read_table(|t| t.trace(0, usize::MAX, &mut seen)).unwrap();
            assert_eq!(seen.0, [(b'S', original.payload().unwrap() as *const _ as usize, 0)]);

            let mut dense = Table::from_items(abi::OBJECT, alloc::vec![node(), Value::int(42)]);
            let names = alloc::vec![Value::int(1), Value::int(2), Value::int(3)];
            let shape = Rc::new(Shape::layout(names.into_boxed_slice(), true));
            dense.fixed = Fixed::filled(shape, [node(), Value::HOLE, node()].into_iter());
            dense.proto = node();
            dense.name = node();
            dense.meta = node();
            dense.keys = node();
            dense.linear.push(node());
            dense.hidden.push(node());
            // Compare every slice with the general table path. A weak
            // key policy has no effect while there are no hashed keys.
            for start in 0..=12 {
                for width in [0, 1, 2, 5, usize::MAX] {
                    let mut fast = Seen(Vec::new());
                    let mut general = Seen(Vec::new());
                    dense.weak = 0;
                    let next = dense.trace(start, width, &mut fast);
                    dense.weak = WEAK_KEYS;
                    assert_eq!(next, dense.trace(start, width, &mut general));
                    assert_eq!(fast.0, general.0);
                    if start == 0 && width == usize::MAX { assert_eq!(fast.0.len(), 9); }
                }
            }
            let (item, proto, key, value) = (node(), node(), node(), node());
            let mut t = Table::from_items(abi::MAP, alloc::vec![item, Value::int(42)]);
            t.proto = proto;
            assert!(matches!(t.put(11, &key, Prop::Plain(value), |_| false), Old::Nothing));
            for (flags, kinds) in [
                (0, b"SSSS"), (WEAK_KEYS, b"SSWG"), (WEAK_VALUES, b"WSSW"),
                (WEAK_KEYS | WEAK_VALUES, b"WSWW"),
            ] {
                t.weak = flags;
                let mut all = Seen(Vec::new());
                assert_eq!(t.trace(0, usize::MAX, &mut all), None);
                assert_eq!(all.0.iter().map(|x| x.0).collect::<Vec<_>>().as_slice(), kinds);
                for width in 1..=9 {
                    let mut slices = Seen(Vec::new());
                    let mut offset = 0;
                    while let Some(next) = t.trace(offset, width, &mut slices) {
                        assert_eq!(next, offset + width);
                        offset = next;
                    }
                    assert_eq!(slices.0, all.0);
                }
                let mut empty = Seen(Vec::new());
                assert_eq!(t.trace(0, 0, &mut empty), Some(0));
                assert_eq!(t.trace(99, usize::MAX, &mut empty), None);
                assert!(empty.0.is_empty());
            }
        });
    }

    #[test]
    fn a_table_has_its_rare_attributes_from_the_first_change_on() {
        use crate::managed::dynamic::image::tests::with_module;
        with_module(|ctx| {
            let mut t = Table::new(abi::OBJECT);
            assert!(t.name.is_nil() && t.linear.is_empty() && t.hidden.is_empty() && t.weak == 0 && t.labels == (0, 0));
            assert!(t.set_weak(0) && t.set_hidden(1, |_| true, false));
            assert!(t.rest.0.is_none());
            let name = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = name.payload().unwrap().strong();
            t.name = name.clone();
            (t.opaque, t.guard, t.labels) = (true, (3, 4), (5, 6));
            let copy = t.copy();
            assert!(copy.name.same(&name));
            assert_eq!((copy.opaque, copy.guard, copy.labels), (false, (0, 0), (5, 6)));
            assert_eq!(name.payload().unwrap().strong(), owners + 2);
            drop((t, copy));
            assert_eq!(name.payload().unwrap().strong(), owners);
            // What every table without any reads never changed.
            assert!(Table::new(abi::CLASS).name.is_nil());
        });
    }

    #[test]
    fn a_layout_that_is_not_kept_goes_with_its_last_owner() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let shape = Rc::new(Shape::layout([ctx.new_text("index").unwrap()].into(), false));
            let weak = Rc::downgrade(&shape);
            let first = Held::of(&shape);
            let second = first.clone();
            assert_eq!(Rc::strong_count(&shape), 3);
            drop((shape, first));
            assert_eq!(weak.strong_count(), 1);
            drop(second);
            assert!(weak.upgrade().is_none());
        });
    }

    #[test]
    fn many_distinct_names_share_shapes_until_their_memory_is_used() {
        use crate::managed::dynamic::image::tests::with_module;
        with_module(|ctx| {
            const FIRST: usize = 300;
            let name = |i| ctx.new_text(&alloc::format!("f{i}")).unwrap();
            for kind in [abi::OBJECT, abi::MAP] {
                let root = Shape::root(kind);
                let mut first = Vec::new();
                // Hashes collide in groups. Selection still requires the complete name.
                let hash = |i: usize| (i * 7 % 31) as u64;
                for i in 0..FIRST { first.push(root.with(&name(i), hash(i)).unwrap()); }
                for (i, kept) in first.iter().enumerate() {
                    let again = root.with(&name(i), hash(i)).unwrap();
                    assert!(Rc::ptr_eq(kept, &again));
                    assert_eq!(again.names.len(), 1);
                    assert!(again.names[0].same(&name(i)));
                }
                assert_eq!(root.room.get(), MAX_NAMES - FIRST);
                let mut shape = first[0].clone();
                let mut charged = FIRST;
                let mut added = 0;
                for i in 1..MAX_GROWN {
                    let cost = i + 1;
                    if root.room.get() < cost {
                        // The minimal profile runs out of shared name storage
                        // before a shape reaches its independent field limit.
                        let left = root.room.get();
                        assert!(shape.with(&name(i), hash(i)).is_none());
                        assert_eq!(root.room.get(), left);
                        assert!(Rc::ptr_eq(&first[0], &root.with(&name(0), hash(0)).unwrap()));
                        // Exercise the same full-depth growth and width limit
                        // under every profile, including enough for one more.
                        added = (cost..=MAX_GROWN + 1).sum::<usize>();
                        root.room.set(left + added);
                    }
                    shape = shape.with(&name(i), hash(i)).unwrap();
                    charged += cost;
                    assert_eq!(root.room.get(), MAX_NAMES + added - charged);
                }
                assert!(shape.with(&name(MAX_GROWN), 7).is_none());
                assert_eq!(root.room.get(), MAX_NAMES + added - FIRST - (2..=MAX_GROWN).sum::<usize>());
                root.room.set(1);
                assert!(first[0].with(&name(FIRST), 7).is_none());
                assert!(root.with(&name(FIRST), 7).is_some() && root.with(&name(FIRST + 1), 7).is_none());
                assert!(Rc::ptr_eq(&first[0], &root.with(&name(0), hash(0)).unwrap()), "what is there stays");
                let mut table = Table::new(kind);
                table.use_fixed(Fixed::filled(first[FIRST - 1].clone(), core::iter::once(Value::int(42))).unwrap());
                table.expose();
                assert!(table.shape_at(0).is_some());
                assert!(table.dictionary());
                table.expose();
                assert!(table.shape_at(0).is_none());
                assert_eq!(table.plain_at(0, &name(FIRST - 1)).unwrap().as_index(), Some(42));
            }
        });
    }

    #[test]
    fn a_removed_field_leads_to_the_shape_without_it() {
        crate::managed::dynamic::image::tests::with_budget(64, 16, |ctx| {
            let name = |i: usize| ctx.new_text(&alloc::format!("f{i}")).unwrap();
            let root = Shape::root(abi::OBJECT);
            let grown = |names: &[usize]| names.iter().fold(root.clone(), |shape, &i| shape.with(&name(i), i as u64).unwrap());
            let all = grown(&[0, 1, 2, 3]);
            for at in 0..4 {
                let rest: Vec<usize> = (0..4).filter(|&i| i != at).collect();
                let less = all.without(at).unwrap();
                assert!(Rc::ptr_eq(&less, &grown(&rest)) && Rc::ptr_eq(&less, &all.without(at).unwrap()));
                let mut table = Table::new(abi::OBJECT);
                table.use_fixed(Fixed::filled(all.clone(), (0..4i32).map(|i| Value::int(i64::from(i)))).unwrap());
                let entry = table.take(at as u64, |k| k.same(&name(at))).unwrap();
                assert!(matches!(entry.val, Prop::Plain(v) if v.as_index() == Some(at as i64)) && entry.key.same(&name(at)));
                assert!(table.take(at as u64, |k| k.same(&name(at))).is_none());
                assert_eq!(table.fixed_fields().unwrap().0, Rc::as_ptr(&less) as usize as u64);
                for (slot, &i) in rest.iter().enumerate() { assert_eq!(table.plain_at(slot, &name(i)).unwrap().as_index(), Some(i as i64)); }
            }
            let mut last = Table::new(abi::OBJECT);
            last.use_fixed(Fixed::filled(grown(&[7]), core::iter::once(Value::int(7))).unwrap());
            assert!(last.take(7, |k| k.same(&name(7))).is_some() && last.fixed.is_none());

            // Always new names use up what they may, and then the fields are hashed.
            let mut table = Table::new(abi::OBJECT);
            table.use_fixed(Fixed::filled(all.clone(), (0..4i32).map(|i| Value::int(i64::from(i)))).unwrap());
            let mut next = 4;
            while table.grown() {
                assert!(table.take(next as u64 - 4, |k| k.same(&name(next - 4))).is_some());
                if table.grown() { assert!(table.grow(&name(next), next as u64, Value::int(next as i64)).is_ok()); }
                next += 1;
                assert!(next < MAX_CHURN);
            }
            assert_eq!((table.entries(), root.room.get() > MAX_NAMES / 2), (3, true));
            assert!(all.without(1).is_some(), "what is there stays");
        });
    }

    #[test]
    fn a_walk_goes_on_after_the_fields_it_visited() {
        crate::managed::dynamic::image::tests::with_budget(64, 16, |ctx| {
            let names: Vec<Value> = (0..6).map(|i| ctx.new_text(&alloc::format!("f{i}")).unwrap()).collect();
            let root = Shape::root(abi::OBJECT);
            // For every number of visited fields and every set of removed ones, once with the rest hashed in the end.
            for (visited, gone, hashed) in (0..=5usize).flat_map(|v| (0..32usize).flat_map(move |g| [(v, g, false), (v, g, true)])) {
                let shape = (0..5).fold(root.clone(), |shape, i| shape.with(&names[i], i as u64).unwrap());
                let mut table = Table::new(abi::OBJECT);
                table.use_fixed(Fixed::filled(shape, (0..5i32).map(|i| Value::int(i64::from(i)))).unwrap());
                let (mut seen, mut cursor) = (table.walked(false), 0);
                for i in 0..visited { assert!(table.entry_at(&mut cursor).unwrap().0.same(&names[i])); }
                for i in (0..5).filter(|i| gone >> i & 1 != 0) { assert!(table.take(i as u64, |k| k.same(&names[i])).is_some()); }
                if hashed { assert!(table.dictionary()); }
                let added = table.fixed.is_some() && table.grow(&names[5], 5, Value::int(5)).is_ok();
                assert!(table.goes_on(&mut seen, &mut cursor));
                let mut left = Vec::new();
                while let Some((_, Prop::Plain(v))) = table.entry_at(&mut cursor) { left.push(v.as_index().unwrap()); }
                let wanted: Vec<i64> = (visited..5).filter(|i| gone >> i & 1 == 0).chain(added.then_some(5)).map(|i| i as i64).collect();
                assert_eq!(left, wanted, "{visited} {gone} {hashed}");
            }
        });
    }

    #[cfg(feature = "aot-regex")]
    #[test]
    fn a_new_list_with_fields_is_described_as_any_other_table() {
        crate::managed::dynamic::image::tests::with_budget(64, 16, |ctx| {
            let shape = Shape::shared_fields(ctx, abi::LIST, &["index", "input", "groups"]).unwrap();
            for count in [0, 1, 5, 13, 14] {
                let mut list = ctx.fielded_list(&shape, count).unwrap();
                for n in 0..count { list.items.push(Value::int(n as i64)); }
                list.fill([Value::int(1), Value::num(2.5), Value::NIL].into_iter());
                assert_eq!((list.items.lie_in_place(), list.fixed.as_ref().unwrap().slots.lie_in_place()), (count <= 13, true));
                list.expose_new();
                let quick = (list.view, alloc::format!("{:?}", list.direct));
                list.expose();
                assert_eq!(quick, (list.view, alloc::format!("{:?}", list.direct)), "{count}");
                let list = ctx.new_placed(list);
                assert!(matches!(&list.payload().unwrap().borrow().kind, Kind::Dynamic(Object::Table(_))));
                // It takes more elements and names, as any list does.
                list.with_table(|t| { for n in count..20 { t.items.push(Value::int(n as i64)); } t.expose(); }).unwrap();
                let more = ctx.new_text("more").unwrap();
                ctx.raw_set(&list, more.clone(), Value::int(7)).unwrap();
                assert_eq!(ctx.raw_get(&list, &more).unwrap().unwrap().as_index(), Some(7));
                assert_eq!(ctx.raw_get(&list, &ctx.new_text("input").unwrap()).unwrap().unwrap().as_index(), None);
                for n in 0..20 { assert_eq!(ctx.raw_get(&list, &Value::int(n)).unwrap().unwrap().as_index(), Some(n)); }
            }
        });
    }

    #[test]
    fn a_new_record_is_described_as_any_other_table() {
        use crate::managed::dynamic::image::tests::with_names;
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["x", "y"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let names = [ctx.constant(0).clone(), ctx.constant(1).clone()];
            let layout = Rc::new(Shape::layout(names.to_vec().into_boxed_slice(), true));
            for kind in [abi::OBJECT, abi::MAP] {
                let grown = ctx.t_shape_of(kind, &names).unwrap();
                for (shape, room, flags) in [(&grown, 2, 0), (&grown, 5, 0), (&grown, 2, CLOSED), (&grown, 2, BOXED), (&layout, 2, 0)] {
                    let mut table = ctx.placed_table(kind, shape, room).unwrap();
                    table.fill([Value::int(1), Value::num(2.5)].into_iter());
                    table.flags = flags;
                    if kind == abi::OBJECT { table.proto = proto.clone(); }
                    let new = table.expose_new();
                    assert_eq!(new, core::ptr::from_ref(&table.direct) as usize as u64);
                    let quick = (table.view, alloc::format!("{:?}", table.direct));
                    table.expose();
                    assert_eq!(quick, (table.view, alloc::format!("{:?}", table.direct)), "{kind} {room} {flags}");
                }
            }
        });
    }

    #[test]
    fn fields_given_as_a_whole_go_in_the_slot_when_they_fit() {
        use crate::managed::dynamic::image::tests::with_names;
        with_names(Rules::FIELDS_ARE_KEYS, &["x", "y"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = child.payload().unwrap().strong();
            let names = [ctx.constant(0).clone(), ctx.constant(1).clone()];
            let shape = ctx.t_shape_of(abi::OBJECT, &names).unwrap();
            let give = |value: &Value| Fixed::filled(shape.clone(), [value.clone(), Value::int(1)].into_iter()).unwrap();
            let slots = |t: &Table| t.fixed.as_ref().map(|f| (f.slots.lie_in_place(), f.slots.len())).unwrap();
            let mut table = ctx.placed_table(abi::OBJECT, ctx.t_root(abi::OBJECT).unwrap(), 2).unwrap();
            for _ in 0..2 {
                table.use_fixed(give(&child));
                assert_eq!(slots(&table), (true, 2));
                assert_eq!(child.payload().unwrap().strong(), owners + 1);
            }
            // A copy has slots of its own.
            let copy = table.copy();
            assert_eq!(slots(&copy), (false, 2));
            assert_eq!(child.payload().unwrap().strong(), owners + 2);
            drop((table, copy));
            assert_eq!(child.payload().unwrap().strong(), owners);
        });
    }

    #[test]
    fn a_name_keeps_several_hints_and_lets_the_oldest_go() {
        let list = core::cell::RefCell::new(Vec::new());
        for n in 0..4 { assert_eq!(keep_hint(&list, (n, 'a'), |x| x.0 == n), None); }
        assert_eq!(keep_hint(&list, (2, 'b'), |x| x.0 == 2), Some((2, 'a')));
        assert_eq!(keep_hint(&list, (4, 'a'), |x| x.0 == 4), Some((0, 'a')));
        assert_eq!(*list.borrow(), [(1, 'a'), (2, 'b'), (3, 'a'), (4, 'a')]);
    }

    fn shaped_literal(ctx: &Context, kind: u32, pairs: &mut [Value]) -> Option<Value> {
        assert_eq!(pairs.len() % 2, 0);
        // SAFETY: the register view covers exactly these complete key/value pairs.
        let regs = unsafe { Regs::new(pairs.as_mut_ptr().cast::<Word>()) };
        ctx.t_new_shaped(kind, pairs.len() / 2, &regs, 0).unwrap()
    }

    #[test]
    fn define_reuses_a_transition_only_for_a_new_enumerable_own_field() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS);
        with_names(rules, &["first", "a longer second name"], |ctx| {
            let first = ctx.constant(0).clone();
            let second = ctx.constant(1).clone();
            let mut pair = [first.clone(), Value::num(10.0)];
            let to = shaped_literal(ctx, abi::OBJECT, &mut pair).unwrap();
            let to2 = shaped_literal(ctx, abi::OBJECT, &mut pair).unwrap();
            assert!(ctx.t_define_step(&to, &second, Value::num(5.0)).is_ok());
            let prior = to.read_table(|t| t.shape_at(1)).flatten().unwrap();
            assert!(ctx.t_define_step(&to, &second, Value::num(9.0)).is_err());
            assert_eq!(ctx.get(&to, &second).unwrap().as_num(), Some(5.0));
            ctx.t_define(&to2, &second, Value::num(6.0), true).unwrap();
            assert_eq!(to2.read_table(|t| t.shape_at(1)).flatten(), Some(prior));
            ctx.t_define(&to2, &second, Value::num(7.0), false).unwrap();
            assert_eq!(ctx.t_field_keys(&to2, false).unwrap().len(), 1);
            ctx.t_define(&to2, &second, Value::num(8.0), true).unwrap();
            assert_eq!(ctx.t_field_keys(&to2, false).unwrap().len(), 2);
            assert_eq!(ctx.get(&to2, &second).unwrap().as_num(), Some(8.0));
        });
    }

    #[test]
    fn spread_clones_slots_without_sharing_storage_or_changing_the_prototype() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS);
        with_names(rules, &["first", "second", "after"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let mut pairs = [ctx.constant(0).clone(), child.clone(), ctx.constant(1).clone(), Value::num(-0.0)];
            let from = shaped_literal(ctx, abi::OBJECT, &mut pairs).unwrap();
            let to = ctx.new_object_with(abi::OBJECT, &proto).unwrap();
            let refs = child.payload().unwrap().strong();
            ctx.t_copy_properties(&to, &from, Some(&[])).unwrap();
            assert_eq!(child.payload().unwrap().strong(), refs + 1);
            let layout = |v: &Value| v.read_table(|t| t.fixed_fields().map(|(shape, _, a)| (shape, a.as_ptr()))).flatten().unwrap();
            assert_eq!(layout(&to).0, layout(&from).0);
            assert_ne!(layout(&to).1, layout(&from).1);
            assert!(ctx.t_get_prototype(&to).same(&proto));
            ctx.t_define(&to, &pairs[0], Value::num(4.0), true).unwrap();
            assert_eq!(child.payload().unwrap().strong(), refs);
            assert!(ctx.get(&from, &pairs[0]).unwrap().same(&child));
            assert_eq!(ctx.get(&to, &pairs[2]).unwrap().as_num().unwrap().to_bits(), (-0.0f64).to_bits());
            let rest = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.t_copy_properties(&rest, &from, Some(&pairs[..1])).unwrap();
            assert!(!ctx.has_own(&rest, &pairs[0]).unwrap());
            assert!(ctx.has_own(&rest, &pairs[2]).unwrap());
            ctx.t_hide(&from, &pairs[2], true).unwrap();
            let other = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.t_copy_properties(&other, &from, Some(&[])).unwrap();
            assert!(ctx.has_own(&other, &pairs[0]).unwrap());
            assert!(!ctx.has_own(&other, &pairs[2]).unwrap());
        });
    }

    #[test]
    fn called_slots_cache_a_position_without_retaining_its_value() {
        use crate::managed::dynamic::image::tests::with_names;
        with_names(Rules::FIELDS_ARE_KEYS, &["action", "v"], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.constant(0);
            let mut pairs = [ctx.constant(1).clone(), Value::NIL, key.clone(), item.clone()];
            let on = shaped_literal(ctx, abi::OBJECT, &mut pairs).unwrap();
            let owners = item.payload().unwrap().strong();
            assert!(ctx.t_read_called(Some(0), &on, key).unwrap().same(&item));
            assert_eq!(item.payload().unwrap().strong(), owners);
            let shape = on.read_table(|t| t.shape_at(1).unwrap()).unwrap();
            {
                let sites = ctx.state().methods.borrow();
                assert_eq!((sites[0].shape, sites[0].slot), (shape, 2));
                assert!(sites[0].function.is_nil());
            }
            assert!(ctx.method_at_site(0, &on, true).is_none());
            ctx.raw_set(&on, key.clone(), Value::int(42)).unwrap();
            assert_eq!(on.read_table(|t| t.shape_at(1)), Some(Some(shape)));
            assert!(ctx.t_read_called(Some(0), &on, key).unwrap().same(&Value::int(42)));
        });
    }

    #[test]
    fn deleting_fields_leads_to_the_shape_of_the_others_and_preserves_their_slots() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS);
        with_names(rules, &["first", "second", "third"], |ctx| {
            let (a, b, c) = (ctx.constant(0).clone(), ctx.constant(1).clone(), ctx.constant(2).clone());
            let make = |pairs: &mut [Value]| shaped_literal(ctx, abi::OBJECT, pairs).unwrap();
            let short = make(&mut [a.clone(), Value::int(10)]);
            let full = make(&mut [a.clone(), Value::int(5), b.clone(), Value::int(7)]);
            let shape = |v: &Value| v.read_table(|t| t.direct.shape).unwrap();
            let original = shape(&full);
            assert_ne!(original, shape(&short));
            assert_eq!(ctx.remove(&full, &b).unwrap().unwrap().as_index(), Some(7));
            assert_eq!(shape(&full), shape(&short));
            assert_eq!(ctx.get(&full, &a).unwrap().as_index(), Some(5));
            ctx.raw_set(&full, b.clone(), Value::int(20)).unwrap();
            assert_eq!(shape(&full), original);
            ctx.raw_set(&full, c.clone(), Value::int(30)).unwrap();
            ctx.remove(&full, &b).unwrap();
            assert_eq!(shape(&full), shape(&make(&mut [a.clone(), Value::int(1), c.clone(), Value::int(2)])));
            ctx.raw_set(&full, b.clone(), Value::int(22)).unwrap();
            let keys = full.read_table(|t| t.first_keys().map(Value::word).collect::<Vec<_>>()).unwrap();
            assert_eq!(keys, [a.word(), c.word(), b.word()]);
            ctx.remove(&short, &a).unwrap();
            assert_eq!(shape(&short), 0);
            assert!(short.read_table(Table::keyless).unwrap());
        });
    }

    #[test]
    fn named_index_sites_keep_keys_separate_and_revoke_nonordinary_views() {
        use crate::managed::dynamic::image::tests::with_names;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS);
        with_names(rules, &["ore", "another field"], |ctx| {
            let (a, b) = (ctx.constant(0).clone(), ctx.constant(1).clone());
            let x = shaped_literal(ctx, abi::OBJECT, &mut [a.clone(), Value::int(4), b.clone(), Value::int(7)]).unwrap();
            let y = shaped_literal(ctx, abi::OBJECT, &mut [b.clone(), Value::int(9), a.clone(), Value::int(12)]).unwrap();
            assert_eq!(ctx.t_named_entry(&x, &a, 0).unwrap().as_index(), Some(4));
            assert!(ctx.state().methods.borrow().is_empty());
            for (record, key, expected) in [(&x, &a, 4), (&y, &a, 12), (&x, &b, 7)] {
                assert_eq!(ctx.t_named_entry(record, key, 1).unwrap().as_index(), Some(expected));
            }
            {
                let sites = ctx.state().methods.borrow();
                assert_eq!(sites[1].function.word(), a.word());
                assert_eq!((sites[1].slot, sites[1].passes), (2, 2));
                assert_eq!(sites[2].function.word(), b.word());
                assert_eq!((sites[2].slot, sites[2].passes), (2, 0));
            }
            y.with_table(|t| t.flags |= BOXED).unwrap();
            assert!(ctx.t_named_entry(&y, &a, 1).is_none());
            assert_eq!(y.read_table(|t| t.direct.shape), Some(0));
            x.with_table(|t| t.keys = y.clone()).unwrap();
            assert_eq!(x.read_table(|t| t.direct.shape), Some(0));
        });
    }

    #[test]
    fn only_a_complete_readable_prefix_has_a_direct_count() {
        let last = u32::MAX - 1;
        assert_eq!(element_bounds(0, true, true), (0, 1));
        assert_eq!(element_bounds(7, false, false), (0, 0));
        assert_eq!(element_bounds(7, true, false), (7, 0));
        assert_eq!(element_bounds(last as usize, true, true), (last, u32::MAX));
        for len in [u32::MAX as usize, usize::MAX] {
            let (n, count) = element_bounds(len, true, true);
            assert_eq!((n, count), (last, 0));
            assert_ne!(n + 1, count);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn list_push_permission_tracks_storage_and_revokes_without_ordinary_append_room() {
        let mut t = Table::new(abi::LIST);
        t.expose();
        let storage = core::ptr::from_ref(&t.items) as usize as u64;
        assert_eq!(t.direct.length, storage);
        assert_eq!(t.direct.room, 0);
        t.items.vec(|v| v.extend([Value::NIL, Value::int(22)]));
        t.expose_items();
        assert_eq!(t.direct.length, storage);
        assert_eq!((t.direct.readable, t.direct.writable, t.direct.count), (2, 2, 3));
        assert_eq!(t.direct.data, t.items.as_ptr() as usize as u64);
        for flag in [WATCHED, READONLY, CLOSED] {
            t.flags = flag;
            t.expose();
            t.expose_items();
            assert_eq!((t.direct.length, t.direct.writable), (0, 0));
            assert_eq!(t.direct.readable, 2);
        }
        t.flags = 0;
        t.scope = true;
        t.expose();
        assert_eq!((t.direct.length, t.direct.writable), (0, 0));
        t.scope = false;
        t.weak = 1;
        t.expose();
        assert_eq!((t.direct.length, t.direct.writable), (0, 0));
        t.weak = 0;
        t.proto = Value::int(1);
        t.expose();
        assert_eq!(t.direct.length, 0);
        t.proto = Value::NIL;
        t.expose();
        assert_eq!(t.direct.length, storage);
        for kind in [abi::TUPLE, abi::OBJECT, abi::MAP] {
            let mut other = Table::new(kind);
            other.expose();
            assert_eq!(other.direct.length, 0);
        }
    }

    #[test]
    fn shaped_literal_reuses_only_the_layout_and_owns_each_result() {
        use crate::managed::dynamic::image::tests::with_names;
        with_names(Rules::FIELDS_ARE_KEYS, &["u", "v", "w"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let mut pairs = [ctx.constant(0).clone(), child, ctx.constant(1).clone(), Value::num(-0.0)];
            let owners = pairs[1].payload().unwrap().strong();
            let shape = |object: &Value| object.read_table(|t| t.fixed.as_ref().unwrap().shape.share()).unwrap();
            let a = shaped_literal(ctx, abi::OBJECT, &mut pairs).unwrap();
            let b = shaped_literal(ctx, abi::OBJECT, &mut pairs).unwrap();
            assert!(Rc::ptr_eq(&shape(&a), &shape(&b)));
            assert!(!a.same(&b));
            assert_eq!(pairs[1].payload().unwrap().strong(), owners + 2);
            assert_eq!(ctx.raw_get(&b, ctx.constant(1)).unwrap().unwrap().word(), Value::num(-0.0).word());
            ctx.raw_set(&a, ctx.constant(0).clone(), Value::int(42)).unwrap();
            assert!(ctx.raw_get(&b, ctx.constant(0)).unwrap().unwrap().same(&pairs[1]));
            pairs[2] = ctx.constant(2).clone();
            let c = shaped_literal(ctx, abi::OBJECT, &mut pairs).unwrap();
            assert!(!Rc::ptr_eq(&shape(&b), &shape(&c)));
            assert!(ctx.raw_get(&c, ctx.constant(1)).unwrap().is_none());
            assert!(ctx.raw_get(&c, ctx.constant(2)).unwrap().is_some());
            let m = shaped_literal(ctx, abi::MAP, &mut pairs).unwrap();
            assert!(!Rc::ptr_eq(&shape(&c), &shape(&m)));
            // A width mismatch must be declined before consuming any values.
            let short = core::iter::once_with(|| -> Value { panic!("unexpected field read") });
            assert!(Fixed::filled(shape(&m), short).is_none());
            drop((a, b, c, m));
            assert_eq!(pairs[1].payload().unwrap().strong(), owners);
        });
    }

    #[test]
    fn shaped_literal_rechecks_keys_and_nil_removal_on_cache_hits() {
        use crate::managed::dynamic::image::tests::with_names;
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::NIL_REMOVES), &["left", "right", "other"], |ctx| {
            let mut pairs = [ctx.constant(0).clone(), Value::int(1), ctx.constant(1).clone(), Value::int(2)];
            assert!(shaped_literal(ctx, abi::MAP, &mut pairs).is_some());
            pairs[3] = Value::NIL;
            assert!(shaped_literal(ctx, abi::MAP, &mut pairs).is_none());
            pairs[3] = Value::int(3);
            pairs[2] = ctx.constant(0).clone();
            assert!(shaped_literal(ctx, abi::MAP, &mut pairs).is_none());
            pairs[2] = ctx.constant(1).clone();
            pairs[0] = ctx.constant(2).clone();
            pairs[0].name_constant(0);
            assert!(shaped_literal(ctx, abi::MAP, &mut pairs).is_none());
            pairs[0] = ctx.constant(0).clone();
            assert!(shaped_literal(ctx, abi::CLASS, &mut pairs).is_none());
            assert!(shaped_literal(ctx, abi::MAP, &mut pairs).is_some());
            assert!(shaped_literal(ctx, abi::OBJECT, &mut []).is_some());
        });
    }

    #[test]
    fn constant_key_adoption_preserves_hidden_names() {
        use crate::managed::dynamic::image::tests::with_names;
        let name = "hidden_property_name";
        with_names(Rules::FIELDS_ARE_KEYS, &[name], |ctx| {
            let dynamic = ctx.new_text(name).unwrap();
            let constant = ctx.constant(0);
            assert!(!dynamic.same(constant));
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.t_define(&object, &dynamic, Value::int(42), false).unwrap();
            assert_eq!(ctx.raw_get(&object, constant).unwrap().unwrap().as_index(), Some(42));
            assert_eq!(object.read_table(|t| t.first_keys().count()), Some(0));
            assert_eq!(object.read_table(|t| t.every_key().count()), Some(1));
            ctx.t_hide(&object, constant, false).unwrap();
            assert_eq!(object.read_table(|t| t.first_keys().count()), Some(1));
        });
    }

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
