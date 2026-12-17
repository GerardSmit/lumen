//! Tables of the dynamic tier: lists, tuples, maps, sets, objects, classes and
//! value types behind one payload. The rules in [`crate::aot_abi::dynamic`]
//! decide how keys, fields and positions behave.
use super::*;
use crate::aot_abi::{position, FROM_END, ONE_BASED};
use crate::table::OrderedMap;

mod access;
mod cursor;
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
    pub items: Vec<Value>,
    map: OrderedMap<Value, Prop>,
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
    /// For a class: the table whose roles apply to the class itself, or NIL.
    pub meta: Value,
    /// Bits the program sets on a table: [`CLOSED`] and [`HAS_MEMBERS`].
    pub flags: u8,
    /// The guard bits of the roles this table holds as a prototype, and the epoch they were read at.
    pub guard: (u32, u8),
    /// A list of the callables that hash and compare the keys, or NIL for the default rules.
    pub keys: Value,
    /// The type codes a program labelled the keys and the values with. A labelled list or map keeps the class of its elements in `name`.
    pub labels: (u32, u32),
    direct: abi::Direct,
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
            kind, items: Vec::new(), map: OrderedMap::new(), proto: Value::NIL, name: Value::NIL,
            linear: Vec::new(), weak: 0, opaque: false, meta: Value::NIL, flags: 0, guard: (0, 0), keys: Value::NIL, labels: (0, 0), direct: abi::Direct::default(),
        }
    }

    /// Describe the elements to compiled code, after any change. Returns the address.
    #[inline]
    pub(super) fn expose(&mut self) -> u64 {
        let listed = matches!(self.kind, abi::LIST | abi::TUPLE);
        let plain = (listed || self.kind == abi::MAP) && self.proto.is_nil() && self.linear.is_empty();
        let n = if plain { u32::try_from(self.items.len()).map_or(0, |n| n.min(u32::MAX - 1)) } else { 0 };
        self.direct = abi::Direct {
            data: self.items.as_mut_ptr() as usize as u64,
            readable: n,
            writable: if self.kind == abi::TUPLE || self.frozen() { 0 } else { n },
            count: if plain && listed { n + 1 } else { 0 },
        };
        core::ptr::from_ref(&self.direct) as usize as u64
    }

    pub fn frozen(&self) -> bool {
        self.flags & READONLY != 0
    }

    pub fn freeze(&mut self) {
        self.flags |= READONLY | CLOSED | SEALED;
    }

    pub fn from_items(kind: u32, items: Vec<Value>) -> Self {
        Self { items, ..Self::new(kind) }
    }

    /// An unfrozen copy sharing every value.
    pub(super) fn copy(&self) -> Self {
        Self {
            kind: self.kind, items: self.items.clone(), map: self.map.clone(), proto: self.proto.clone(),
            name: self.name.clone(), linear: self.linear.clone(), weak: self.weak, opaque: false,
            meta: self.meta.clone(), flags: if self.frozen() { self.flags & !(READONLY | SEALED | CLOSED) } else { self.flags }, guard: (0, 0), keys: self.keys.clone(), labels: self.labels, direct: abi::Direct::default(),
        }
    }

    /// Replace the values for which `f` gives a replacement.
    pub(super) fn map_values(&mut self, mut f: impl FnMut(&Value) -> Res<Option<Value>>) -> Res<()> {
        for item in &mut self.items {
            if let Some(v) = f(item)? { *item = v; }
        }
        for pos in 0..self.map.slots() {
            if let Some(Prop::Plain(v)) = self.map.val_mut(pos) {
                if let Some(new) = f(v)? { *v = new; }
            }
        }
        Ok(())
    }

    /// Live entries of the hashed part.
    pub fn entries(&self) -> usize { self.map.len() }

    pub(super) fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        let (weak_keys, weak_values) = (self.weak & WEAK_KEYS != 0, self.weak & WEAK_VALUES != 0);
        let edges = self.items.iter().map(move |v| if weak_values { Edge::Weak(v) } else { Edge::Strong(v) })
            .chain([&self.proto, &self.name, &self.meta, &self.keys].into_iter().map(Edge::Strong))
            .chain(self.linear.iter().map(Edge::Strong))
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
        }
        let mut dead = Vec::new();
        for (pos, e) in self.map.iter_pos() {
            let key = weak_keys && e.key.payload().is_some_and(&mut garbage);
            let value = weak_values && e.val.edges().any(|v| v.payload().is_some_and(&mut garbage));
            if key || value { dead.push(pos); }
        }
        for pos in dead { self.map.remove(pos); }
    }

    pub(super) fn find(&self, hash: u64, mut same: impl FnMut(&Value) -> bool) -> Option<usize> {
        self.map.find(hash, |k| same(k))
    }

    pub(super) fn prop(&self, pos: usize) -> Option<&Prop> {
        self.map.get(pos).map(|e| &e.val)
    }

    /// The plain value of the entry at `pos` when its key is the very object `key`.
    pub(super) fn plain_at(&self, pos: usize, key: &Value) -> Option<Value> {
        match self.map.get(pos) {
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
        if self.map.get(pos).is_none_or(|e| !e.key.same(key)) { return Err(value); }
        match self.map.val_mut(pos) {
            Some(Prop::Plain(v)) => Ok(core::mem::replace(v, value)),
            _ => Err(value),
        }
    }

    pub(super) fn find_prop(&self, hash: u64, same: impl FnMut(&Value) -> bool) -> Option<Prop> {
        self.find(hash, same).and_then(|p| self.prop(p)).cloned()
    }

    /// Store a property under a key in the hashed part.
    pub(super) fn put(&mut self, hash: u64, key: &Value, value: Prop, same: impl FnMut(&Value) -> bool) -> Old {
        if let Some(p) = self.find(hash, same) {
            if let Some(slot) = self.map.val_mut(p) { return Old::Prop(core::mem::replace(slot, value)); }
        }
        if !self.map.try_reserve(1) { return Old::Full; }
        self.map.insert_new(hash, key.clone(), value);
        Old::Nothing
    }

    pub(super) fn take(&mut self, hash: u64, mut same: impl FnMut(&Value) -> bool) -> Option<crate::table::Entry<Value, Prop>> {
        self.map.find_remove(hash, |k| same(k))
    }

    /// An insertion takes the place of the entry removed last.
    pub(super) fn reuse_entries(&mut self) { self.map.set_reuse(true) }
    pub(super) fn reserve_entries(&mut self, n: usize) -> bool { self.map.try_reserve(n) }

    /// The next live hashed entry for a logical cursor that survives mutation.
    pub(super) fn entry_at(&self, cursor: &mut u64) -> Option<(Value, Prop)> {
        self.map.next_from_cursor(cursor).map(|(_, e)| (e.key.clone(), e.val.clone()))
    }

    pub(super) fn first_entries(&self) -> impl Iterator<Item = (&Value, &Prop)> {
        self.map.iter().map(|e| (&e.key, &e.val))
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

/// Kinds whose names are fields, with identity and prototype lookup.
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
        abi::BOOL => Some(abi::ON_BOOL),
        abi::INT | abi::NUM | abi::INT32 | abi::FLOAT32 => Some(abi::ON_NUMBER),
        abi::NATIVE => Some(abi::ON_FUNCTION),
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
