//! Specialize only exact string keys and immediate numbers. Ordinary operations
//! that require borrowed entries materialize a table once. The keys move there,
//! so neither GC traversal nor an outstanding iterator sees duplicate handles.

use super::{Map, PyDict, Storage, Version, Watch};
use crate::object::{Kind, Obj, PyStr, Value};
use lumen_vm::table::record::{self, Hints, Number, NumericRecord};
use std::cell::{OnceCell, Ref, RefCell};

pub(crate) type Row = NumericRecord<Obj>;

#[derive(Clone, Default)]
pub(super) struct Compact {
    pub(super) row: RefCell<Row>,
    expanded: OnceCell<Box<Map>>,
}

#[inline]
pub(super) fn number(v: &Value) -> Option<Number> {
    match v {
        Value::Int(i) => Some(Number::Int(*i)),
        Value::Float(f) => Some(Number::Float(*f)),
        _ => None,
    }
}

#[inline]
pub(super) fn value(n: Number) -> Value {
    match n {
        Number::Int(i) => Value::Int(i),
        Number::Float(f) => Value::Float(f),
    }
}

#[inline]
pub(super) fn exact_str(key: &Value) -> Option<&PyStr> {
    let Value::Obj(o) = key else { return None };
    let Kind::Str(s) = &o.kind else { return None };
    o.cls.is_none().then_some(s)
}

#[inline]
fn name(key: &Obj) -> &PyStr {
    let Kind::Str(s) = &key.kind else {
        unreachable!()
    };
    s
}

/// Single-byte strings have a collision-free immediate key, so a literal
/// and an independently allocated return key compare equal in native code.
/// Longer strings can hit by identity. No original key object is replaced.
#[inline]
pub(crate) fn key_id(key: &Obj) -> usize {
    match name(key).s.as_bytes() {
        [b] => record::byte_key(*b),
        _ => key.gc_box() as *const _ as usize,
    }
}

const _: () = assert!(align_of::<lumen_vm::heap::GcBox<crate::object::Object>>() >= 2);

#[inline]
pub(super) fn find_str(map: &Map, hash: i64, s: &str) -> Option<usize> {
    map.find(hash as u64, |k| match k {
        Value::Obj(o) => matches!(&o.kind, Kind::Str(p) if &*p.s == s),
        _ => false,
    })
}

#[cold]
fn expand(row: Row) -> Map {
    let mut m = Map::default();
    for (key, n) in row.into_fields() {
        m.insert_new(name(&key).hash() as u64, Value::Obj(key), value(n));
    }
    m
}

impl Compact {
    fn new(row: Row) -> Self {
        Self {
            row: RefCell::new(row),
            expanded: OnceCell::new(),
        }
    }

    pub(super) fn is_inline(&self) -> bool {
        self.expanded.get().is_none()
    }

    pub(super) fn len(&self) -> usize {
        match self.expanded.get() {
            Some(m) => m.len(),
            None => self.row.borrow().len(),
        }
    }

    pub(super) fn entries(&self) -> &Map {
        self.expanded
            .get_or_init(|| Box::new(expand(self.row.take())))
    }

    pub(super) fn take_map(&mut self) -> Map {
        match self.expanded.take() {
            Some(m) => *m,
            None => expand(self.row.take()),
        }
    }

    #[inline]
    pub(super) fn find_str(&self, hash: i64, s: &str) -> Option<usize> {
        if let Some(m) = self.expanded.get() {
            return find_str(m, hash, s);
        }
        let row = self.row.borrow();
        let position = row.keys().position(|k| {
            let p = name(k);
            Map::same_hash(p.hash() as u64, hash as u64) && &*p.s == s
        });
        position
    }

    pub(super) fn append(&mut self, hash: i64, key: &Value, val: &Value) -> Option<usize> {
        let row = self.row.get_mut();
        if !record::can_append(row.len()) || hash != exact_str(key)?.hash() {
            return None;
        }
        let Value::Obj(k) = key else { return None };
        row.push(k.clone(), key_id(k), number(val)?)
    }
}

/// A fingerprint only influences which literal allocations to try, never a
/// successful lookup. Every literal validates all keys, values and duplicates.
fn prefixes(row: &Row) -> impl Iterator<Item = (usize, u32)> + '_ {
    record::fingerprints(row.keys().map(|k| name(k).hash() as u32))
}

pub(crate) fn train(hints: &Hints, row: &Row) {
    hints.train(prefixes(row));
}

impl PyDict {
    pub(crate) fn packed(row: Row) -> Self {
        Self {
            storage: Storage::Record(Compact::new(row)),
            version: Version::default(),
            watch: Watch::default(),
        }
    }

    #[inline]
    pub(crate) fn row(&self) -> Option<Ref<'_, Row>> {
        match &self.storage {
            Storage::Record(c) if c.is_inline() => Some(c.row.borrow()),
            _ => None,
        }
    }

    /// Exact-string subscription in the shared interpreter. As in native code,
    /// only a proven key identity can bypass ordinary equality.
    #[inline]
    pub(crate) fn record_get(&self, key: &Value) -> Option<Value> {
        let row = self.row()?;
        let Value::Obj(k) = key else { return None };
        exact_str(key)?;
        let slot = row.find_identity(key_id(k))?;
        row.get(slot).map(value)
    }

    /// Overwrite a number or append to a trained prefix. An identity miss
    /// alone does not prove a new key: also compare any non-interned names.
    #[inline]
    pub(crate) fn record_set(&mut self, key: &Value, val: &Value) -> bool {
        if self.watch() != 0 || number(val).is_none() {
            return false;
        }
        let Some(row) = self.row() else { return false };
        let Value::Obj(k) = key else { return false };
        let Some(s) = exact_str(key) else {
            return false;
        };
        let slot = row.find_identity(key_id(k));
        if slot.is_none()
            && (!record::can_append(row.len())
                || (s.s.len() != 1 && row.keys().any(|old| name(old).s == s.s)))
        {
            return false;
        }
        drop(row);
        if let Some(i) = slot {
            self.set_val(i, val.clone());
        } else {
            self.insert_new(s.hash(), key.clone(), val.clone());
        }
        true
    }

    /// The binding has to prove that a dict lookup cannot invoke a custom
    /// __eq__. Disallow tombstones too: outstanding iterators use slot numbers.
    pub(crate) fn candidate(&self) -> Option<Row> {
        if !record::inline_width(self.len()) || self.slots() != self.len() || self.watch() != 0 {
            return None;
        }
        let mut row = Row::default();
        for e in self.entries()?.iter() {
            let s = exact_str(&e.key)?;
            if !Map::same_hash(e.hash, s.hash() as u64) {
                return None;
            }
            let Value::Obj(k) = &e.key else { return None };
            row.push(k.clone(), key_id(k), number(&e.val)?)?;
        }
        Some(row)
    }

    pub(crate) fn promote(&mut self, hints: &Hints, row: Row) {
        train(hints, &row);
        // GetGlobal caches a raw entry address for the lifetime of a version
        // tag. A read must neither invalidate that tag nor relocate the entry.
        // Train later literals even if this particular map needs to stay put.
        if self.version_tag() == 0 {
            self.storage = Storage::Record(Compact::new(row));
        }
    }

    /// All operands were evaluated before BUILD_MAP. Leave them untouched on
    /// failure so ordinary insertion preserves comparison and exception order.
    pub(crate) fn literal(hints: &Hints, items: &[Value]) -> Option<Self> {
        if !record::inline_width(items.len() / 2) {
            return None;
        }
        let mut row = Row::default();
        for kv in items.as_chunks::<2>().0 {
            let s = exact_str(&kv[0])?;
            let n = number(&kv[1])?;
            if row.keys().any(|k| name(k).s == s.s) {
                return None;
            }
            let Value::Obj(k) = &kv[0] else { return None };
            row.push(k.clone(), key_id(k), n)?;
        }
        let (_, key) = prefixes(&row).last()?;
        hints.prefers_inline(key).then(|| Self::packed(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::hash_str;

    fn point() -> PyDict {
        let mut d = PyDict::new();
        d.insert_new(hash_str("x"), Value::str("x"), Value::Int(i64::MAX));
        d.insert_new(hash_str("y"), Value::str("y"), Value::Float(-0.));
        d
    }

    #[test]
    fn version_cloning_and_borrowed_entries_survive_representation_changes() {
        let mut d = point();
        let row = d.candidate().unwrap();
        d.promote(&Hints::default(), row);
        assert_eq!(d.version_tag(), 0);
        let initial = d.version();
        assert!(d.row().is_some());
        d.set_val(0, Value::Int(i64::MAX));
        assert_eq!(d.version(), initial);
        d.set_val(1, Value::Float(0.));
        assert_ne!(d.version(), initial);
        let mut copy = d.clone();
        assert_eq!(copy.version_tag(), 0);
        let e = d.get(0).unwrap();
        assert!(e.val.is(&Value::Int(i64::MAX)));
        assert!(std::ptr::eq(e, d.iter().next().unwrap()));
        assert!(d.row().is_none());
        assert!(copy.row().is_some());
        let ver = d.version();
        d.set_val(0, Value::Float(3.));
        assert_ne!(ver, d.version());
        assert!(copy.value(0).unwrap().is(&Value::Int(i64::MAX)));
        let old = copy.take_all();
        assert_eq!(old.len(), 2);
        assert!(copy.is_empty());
        assert_eq!(old.slots(), 2);
        assert_eq!(old.last_live(), Some(1));
        assert!(old.row().is_some());
    }

    #[test]
    fn heap_visitor_can_read_entries_while_traversing_record_keys() {
        let mut d = point();
        let row = d.candidate().unwrap();
        d.promote(&Hints::default(), row);
        let obj = crate::object::Object::new(Kind::Dict(RefCell::new(d)));
        let Kind::Dict(data) = &obj.kind else {
            unreachable!()
        };
        let mut seen = Vec::new();
        crate::heap::traverse(&obj, &mut |k| seen.push(k.clone()));
        assert!(data.borrow().row().is_some());
        assert_eq!(seen.len(), 2);

        let mut i = 0;
        crate::heap::traverse(&obj, &mut |k| {
            assert!(Obj::ptr_eq(&seen[i], k));
            let d = data.borrow();
            let entry = d.get(i).unwrap();
            assert!(entry.key.is(&Value::Obj(k.clone())));
            i += 1;
        });
        assert_eq!(i, 2);
        assert!(data.borrow().row().is_none());
    }

    #[test]
    fn watched_sparse_and_non_string_dicts_remain_ordinary() {
        let mut d = point();
        d.set_watch(1);
        assert!(d.candidate().is_none());
        d.set_watch(0);
        d.remove(0);
        d.insert_new(hash_str("z"), Value::str("z"), Value::Int(5));
        assert!(d.candidate().is_none());
        let mut d = point();
        d.insert_new(1, Value::Int(1), Value::Int(1));
        assert!(d.candidate().is_none());
    }

    #[cfg(feature = "jit")]
    #[test]
    fn native_subscript_guards_match_live_string_and_dict_objects() {
        use crate::object::{DICT_KIND, STR_CORE, STR_KIND};
        let Value::Obj(k) = Value::str("x") else {
            unreachable!()
        };
        let Kind::Str(s) = &k.kind else {
            unreachable!()
        };
        let base = std::ptr::from_ref(&k.kind);
        assert_eq!(std::ptr::from_ref(&s.s) as usize, base as usize + STR_CORE);
        let d = Kind::Dict(RefCell::new(point()));
        // SAFETY: Kind is repr(u8), its discriminant is the first byte.
        assert_eq!(unsafe { *base.cast::<u8>() }, STR_KIND);
        // SAFETY: as above.
        assert_eq!(unsafe { *std::ptr::from_ref(&d).cast::<u8>() }, DICT_KIND);
        assert_eq!(key_id(&k), record::byte_key(b'x'));
    }

    #[cfg(feature = "jit")]
    #[test]
    fn storage_tag_and_payload_offsets_used_by_native_code_are_live() {
        use super::super::{DictLayout, DICT_LAYOUT};
        let tag = |d: &PyDict| {
            // SAFETY: the live repr(u8) payload starts with its discriminant.
            unsafe { *std::ptr::from_ref(d).cast::<u8>().add(DICT_LAYOUT.kind) }
        };
        let mut d = point();
        assert_eq!(tag(&d), DictLayout::TABLE);
        assert_eq!(tag(&PyDict::new_set()), DictLayout::SET);
        let base = std::ptr::from_ref(&d) as usize;
        let Storage::Table(m) = &d.storage else {
            unreachable!()
        };
        assert_eq!(
            std::ptr::from_ref(m) as usize + Map::ENTRIES_OFFSET,
            base + DICT_LAYOUT.entries
        );
        let row = d.candidate().unwrap();
        d.promote(&Hints::default(), row);
        let Storage::Record(c) = &d.storage else {
            unreachable!()
        };
        assert_eq!(
            std::ptr::from_ref(&c.row) as usize,
            base + DICT_LAYOUT.record
        );
        assert_eq!(tag(&d), DictLayout::RECORD);
        d.get(0).unwrap();
        assert_eq!(tag(&d), DictLayout::RECORD);
        let Storage::Record(c) = &d.storage else {
            unreachable!()
        };
        assert!(c.row.borrow().is_empty());
    }
}
