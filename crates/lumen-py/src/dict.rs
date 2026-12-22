//! Python's dict and set storage. A dict is a [`lumen_vm::table::OrderedMap`] (CPython's compact
//! layout); a set is CPython's open-addressing table, kept here because its iteration order
//! differs. Hashing and equality that may run user code live in the interpreter; the tables only
//! do the native fast comparisons and hand back the candidates that need a full `__eq__`.

use crate::object::{Kind, Obj, Value};
use crate::watch::{self, DictEvent};
use lumen_vm::table::{KeyEq, OrderedMap};
use std::cell::Cell;

mod record;
use record::Compact;
pub(crate) use record::{key_id, train, Row};

pub type Entry = lumen_vm::table::Entry<Value, Value>;
pub type Lookup = lumen_vm::table::Lookup<Value>;

static NEXT_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// PEP 509's version tag: assigned on first request from a counter shared by every dict, and
/// dropped by each mutation so the next request hands out a fresh one. A copy starts untagged.
#[derive(Default)]
struct Version(Cell<u64>);

impl Clone for Version {
    fn clone(&self) -> Version {
        Version::default()
    }
}

/// Bit `i` set: watcher `i` is told of the changes. A copy is not watched.
#[derive(Default)]
struct Watch(Cell<u8>);

impl Clone for Watch {
    fn clone(&self) -> Watch {
        Watch::default()
    }
}

const SET_MIN: usize = 8;
const SET_LINEAR: usize = 9;

/// CPython's set table: open addressing with linear probes, so iteration order matches for
/// hashes that are deterministic (ints, floats, tuples of those).
#[derive(Clone, Default)]
struct SetTable {
    entries: Vec<Option<Entry>>,
    dummy: Vec<bool>,
    live: usize,
    fill: usize,
}

type Map = OrderedMap<Value, Value>;

/// A set and a map were already mutually exclusive. Reuse the map's space for
/// compact fields rather than adding a pointer or a buffer to every dictionary.
/// With repr(u8) each variant is a C-layout (tag, payload) pair.
#[repr(u8)]
#[derive(Clone)]
enum Storage {
    Table(Map) = DictLayout::TABLE,
    Set(Box<SetTable>) = DictLayout::SET,
    Record(Compact) = DictLayout::RECORD,
}

impl Default for Storage {
    fn default() -> Self {
        Self::Table(Map::default())
    }
}

#[derive(Clone, Default)]
pub struct PyDict {
    storage: Storage,
    version: Version,
    watch: Watch,
}

impl PyDict {
    #[inline]
    fn is_set(&self) -> bool {
        matches!(self.storage, Storage::Set(_))
    }

    /// The public borrowed-entry API needs real, stable key/value pairs.
    /// Project once on demand. A hot numeric read uses `value` instead.
    fn entries(&self) -> Option<&Map> {
        match &self.storage {
            Storage::Table(m) => Some(m),
            Storage::Set(_) => None,
            Storage::Record(c) => Some(c.entries()),
        }
    }

    fn table_mut(&mut self) -> &mut Map {
        if let Storage::Record(c) = &mut self.storage {
            self.storage = Storage::Table(c.take_map());
        }
        let Storage::Table(m) = &mut self.storage else { unreachable!() };
        m
    }
}

fn key_eq(a: &Value, b: &Value) -> KeyEq {
    match fast_eq(a, b) {
        Some(true) => KeyEq::Equal,
        Some(false) => KeyEq::NotEqual,
        None => KeyEq::Slow,
    }
}

/// Native equality for keys whose comparison cannot run user code; `None` means "ask the VM".
pub fn fast_eq(a: &Value, b: &Value) -> Option<bool> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(x == y),
        (Value::None, Value::None) => Some(true),
        (Value::Bool(x), Value::Bool(y)) => Some(x == y),
        (Value::Bool(x), Value::Int(y)) | (Value::Int(y), Value::Bool(x)) => Some(*x as i64 == *y),
        (Value::Float(x), Value::Float(y)) => {
            Some(x == y || (x.is_nan() && x.to_bits() == y.to_bits()))
        }
        (Value::Float(x), Value::Int(y)) | (Value::Int(y), Value::Float(x)) => {
            Some(*x == *y as f64 && (*y as f64) as i64 == *y)
        }
        (Value::Float(x), Value::Bool(y)) | (Value::Bool(y), Value::Float(x)) => {
            Some(*x == *y as i64 as f64)
        }
        (Value::Obj(x), Value::Obj(y)) => {
            if Obj::ptr_eq(x, y) {
                return Some(true);
            }
            if x.cls.is_some() || y.cls.is_some() {
                return None;
            }
            match (&x.kind, &y.kind) {
                (Kind::Str(s), Kind::Str(t)) => Some(s.s == t.s),
                (Kind::Tuple(s), Kind::Tuple(t)) => {
                    if s.len() != t.len() {
                        return Some(false);
                    }
                    for (p, q) in s.iter().zip(t.iter()) {
                        match fast_eq(p, q) {
                            Some(true) => {}
                            Some(false) => return Some(false),
                            None => return None,
                        }
                    }
                    Some(true)
                }
                (Kind::Int(s), Kind::Int(t)) => Some(s == t),
                (Kind::Bytes(s), Kind::Bytes(t)) => Some(s == t),
                (
                    Kind::Str(_) | Kind::Tuple(_) | Kind::Bytes(_),
                    Kind::Str(_) | Kind::Tuple(_) | Kind::Bytes(_),
                ) => Some(false),
                _ => None,
            }
        }
        (Value::Obj(o), Value::Int(_) | Value::Bool(_) | Value::None | Value::Float(_))
        | (Value::Int(_) | Value::Bool(_) | Value::None | Value::Float(_), Value::Obj(o)) => {
            let plain = o.cls.is_none();
            let int_vs_int = matches!(&o.kind, Kind::Int(_))
                && !matches!(a, Value::Float(_) | Value::None)
                && !matches!(b, Value::Float(_) | Value::None);
            if plain
                && (matches!(&o.kind, Kind::Str(_) | Kind::Tuple(_) | Kind::Bytes(_)) || int_vs_int)
            {
                Some(false)
            } else {
                None
            }
        }
        (Value::None, _) | (_, Value::None) => Some(false),
        _ => None,
    }
}

impl SetTable {
    fn slot_probe(&self, hash: u64, mut visit: impl FnMut(usize) -> bool) {
        let mask = self.entries.len() - 1;
        let mut i = (hash as usize) & mask;
        let mut perturb = hash;
        loop {
            let probes = if i + SET_LINEAR <= mask {
                SET_LINEAR
            } else {
                0
            };
            for k in 0..=probes {
                if visit(i + k) {
                    return;
                }
            }
            perturb >>= 5;
            i = i
                .wrapping_mul(5)
                .wrapping_add(1)
                .wrapping_add(perturb as usize)
                & mask;
        }
    }

    fn lookup(&self, hash: u64, key: &Value) -> Lookup {
        if self.entries.is_empty() {
            return Lookup::Missing;
        }
        let mut found = None;
        let mut slow: Vec<(usize, Value)> = Vec::new();
        self.slot_probe(hash, |s| match &self.entries[s] {
            None => !self.dummy[s],
            Some(e) => {
                if e.hash == hash {
                    match key_eq(&e.key, key) {
                        KeyEq::Equal => {
                            found = Some(s);
                            return true;
                        }
                        KeyEq::NotEqual => {}
                        KeyEq::Slow => slow.push((s, e.key.clone())),
                    }
                }
                false
            }
        });
        if let Some(s) = found {
            Lookup::Found(s)
        } else if slow.is_empty() {
            Lookup::Missing
        } else {
            Lookup::Slow(slow)
        }
    }

    fn insert_clean(entries: &mut [Option<Entry>], e: Entry) {
        let mask = entries.len() - 1;
        let mut i = (e.hash as usize) & mask;
        let mut perturb = e.hash;
        loop {
            let probes = if i + SET_LINEAR <= mask {
                SET_LINEAR
            } else {
                0
            };
            for k in 0..=probes {
                if entries[i + k].is_none() {
                    entries[i + k] = Some(e);
                    return;
                }
            }
            perturb >>= 5;
            i = i
                .wrapping_mul(5)
                .wrapping_add(1)
                .wrapping_add(perturb as usize)
                & mask;
        }
    }

    fn resize(&mut self, minused: usize) {
        let mut newsize = SET_MIN;
        while newsize <= minused {
            newsize <<= 1;
        }
        let old = std::mem::take(&mut self.entries);
        let mut entries: Vec<Option<Entry>> = vec![None; newsize];
        for e in old.into_iter().flatten() {
            Self::insert_clean(&mut entries, e);
        }
        self.entries = entries;
        self.dummy = vec![false; newsize];
        self.fill = self.live;
    }

    fn insert(&mut self, hash: u64, key: Value, val: Value) -> usize {
        if self.entries.is_empty() {
            self.entries = vec![None; SET_MIN];
            self.dummy = vec![false; SET_MIN];
        }
        let mut free: Option<usize> = None;
        let mut unused = 0usize;
        self.slot_probe(hash, |s| {
            if self.entries[s].is_none() {
                if self.dummy[s] {
                    if free.is_none() {
                        free = Some(s);
                    }
                    false
                } else {
                    unused = s;
                    true
                }
            } else {
                false
            }
        });
        let e = Entry { hash, key, val };
        if let Some(s) = free {
            self.entries[s] = Some(e);
            self.dummy[s] = false;
            self.live += 1;
            return s;
        }
        self.entries[unused] = Some(e);
        self.live += 1;
        self.fill += 1;
        let mask = self.entries.len() - 1;
        if self.fill * 5 >= mask * 3 {
            let target = if self.live > 50000 {
                self.live * 2
            } else {
                self.live * 4
            };
            self.resize(target);
            return self.slot_of(hash);
        }
        unused
    }

    fn slot_of(&self, hash: u64) -> usize {
        let mut out = 0;
        self.slot_probe(hash, |s| {
            if matches!(&self.entries[s], Some(e) if e.hash == hash) {
                out = s;
                true
            } else {
                self.entries[s].is_none()
            }
        });
        out
    }

    fn remove(&mut self, idx: usize) -> Option<Entry> {
        let e = self.entries.get_mut(idx)?.take()?;
        self.dummy[idx] = true;
        self.live -= 1;
        Some(e)
    }

    fn clear(&mut self) {
        self.dummy.clear();
        self.fill = 0;
        self.entries.clear();
        self.live = 0;
    }

    /// Mirrors CPython's `set_merge`: presizing and, when the target is empty, reinserting in the
    /// source's table order.
    fn merge(&mut self, other: &SetTable) {
        if self.entries.is_empty() {
            self.entries = vec![None; SET_MIN];
            self.dummy = vec![false; SET_MIN];
        }
        let mask = self.entries.len() - 1;
        if (self.fill + other.live) * 5 >= mask * 3 {
            self.resize((self.live + other.live) * 2);
        }
        if self.fill == 0 {
            if self.entries.len() == other.entries.len() && other.fill == other.live {
                self.entries = other.entries.clone();
                self.dummy = vec![false; self.entries.len()];
            } else {
                for e in other.entries.iter().flatten() {
                    Self::insert_clean(&mut self.entries, e.clone());
                }
            }
            self.live = other.live;
            self.fill = other.live;
            return;
        }
        for e in other.entries.iter().flatten() {
            if matches!(self.lookup(e.hash, &e.key), Lookup::Found(_)) {
                continue;
            }
            self.insert(e.hash, e.key.clone(), e.val.clone());
        }
    }
}

/// Byte offsets for native code. Check the byte at `kind` before accessing
/// the payload. A materialized record retains its tag and has an empty row.
pub struct DictLayout {
    pub kind: usize,
    pub entries: usize,
    pub record: usize,
    pub version: usize,
    pub watch: usize,
}

impl DictLayout {
    /// An ordinary map. Only this tag permits access through `entries`.
    pub const TABLE: u8 = 0;
    /// The separate set table. Neither payload offset applies.
    pub const SET: u8 = 1;
    /// A compact cell. Check the borrow, length and key before using a slot.
    pub const RECORD: u8 = 2;
}

#[cfg(feature = "jit")]
#[repr(C)]
struct Variant<T>(u8, T);

#[cfg(feature = "jit")]
const DATA: usize = std::mem::offset_of!(PyDict, storage);
#[cfg(feature = "jit")]
pub const DICT_LAYOUT: DictLayout = DictLayout {
    kind: DATA,
    entries: DATA + std::mem::offset_of!(Variant<Map>, 1) + Map::ENTRIES_OFFSET,
    record: DATA + std::mem::offset_of!(Variant<Compact>, 1) + std::mem::offset_of!(Compact, row),
    version: std::mem::offset_of!(PyDict, version),
    watch: std::mem::offset_of!(PyDict, watch),
};

const _: () = assert!(size_of::<Storage>() <= size_of::<Map>() + align_of::<Map>());

impl PyDict {
    pub fn new() -> PyDict {
        PyDict::default()
    }

    pub fn new_set() -> PyDict {
        PyDict {
            storage: Storage::Set(Box::default()),
            version: Version::default(),
            watch: Watch::default(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.storage {
            Storage::Set(s) => s.live,
            Storage::Table(m) => m.len(),
            Storage::Record(c) => c.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn slots(&self) -> usize {
        match &self.storage {
            Storage::Set(s) => s.entries.len(),
            Storage::Table(m) => m.slots(),
            Storage::Record(c) => c.len(),
        }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&Entry> {
        match &self.storage {
            Storage::Set(s) => s.entries.get(idx).and_then(|e| e.as_ref()),
            Storage::Table(m) => m.get(idx),
            Storage::Record(c) => c.entries().get(idx),
        }
    }

    #[inline]
    pub(crate) fn value(&self, idx: usize) -> Option<Value> {
        if let Some(row) = self.row() {
            return row.get(idx).map(record::value);
        }
        self.get(idx).map(|e| e.val.clone())
    }

    #[inline]
    /// Replace the `str` keys by the shared objects of their texts.
    pub(crate) fn share_names(&mut self, names: &mut lumen_vm::table::Names<Obj>) {
        let Storage::Table(m) = &mut self.storage else { return };
        for at in 0..m.slots() {
            if let Some(Value::Obj(k)) = m.key_mut(at) {
                if k.cls.is_none() && k.as_str_kind().is_some() {
                    *k = names.of(k);
                }
            }
        }
    }

    pub fn set_val(&mut self, idx: usize, val: Value) {
        let mask = self.watch.0.get();
        if mask != 0 {
            if let Some(e) = self.get(idx) {
                let me = self as *const PyDict as usize;
                watch::dict_event(mask, me, DictEvent::Modified, Some(&e.key), Some(&val));
            }
        }
        let slot = match &mut self.storage {
            Storage::Set(s) => s.entries.get_mut(idx).and_then(|e| e.as_mut()).map(|e| &mut e.val),
            Storage::Record(c) if c.is_inline() => {
                if let Some(n) = record::number(&val) {
                    let row = c.row.get_mut();
                    if let Some(old) = row.get(idx) {
                        if !record::value(old).is(&val) {
                            self.version.0.set(0);
                        }
                        row.set(idx, n);
                    }
                    return;
                }
                self.table_mut().val_mut(idx)
            }
            _ => self.table_mut().val_mut(idx),
        };
        if let Some(slot) = slot {
            let changed = !slot.is(&val);
            *slot = val;
            if changed {
                self.version.0.set(0);
            }
        }
    }

    /// The watchers of the dict, one bit each.
    pub fn watch(&self) -> u8 {
        self.watch.0.get()
    }

    pub fn set_watch(&self, mask: u8) {
        self.watch.0.set(mask);
    }

    /// Tells the watchers that the dict was filled from another one in one step.
    pub fn notify_cloned(&self) {
        let mask = self.watch.0.get();
        if mask != 0 {
            watch::dict_event(
                mask,
                self as *const PyDict as usize,
                DictEvent::Cloned,
                None,
                None,
            );
        }
    }

    /// The version tag if one is assigned since the last change, else 0 (no tag handed out).
    #[inline]
    pub fn version_tag(&self) -> u64 {
        self.version.0.get()
    }

    /// The PEP 509 version tag (`ma_version_tag`).
    pub fn version(&self) -> u64 {
        if self.version.0.get() == 0 {
            let v = NEXT_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.version.0.set(v);
        }
        self.version.0.get()
    }

    #[inline]
    pub fn next_live(&self, mut pos: usize) -> Option<usize> {
        match &self.storage {
            Storage::Set(s) => {
                while pos < s.entries.len() {
                    if s.entries[pos].is_some() {
                        return Some(pos);
                    }
                    pos += 1;
                }
                None
            }
            Storage::Table(m) => m.next_live(pos),
            Storage::Record(c) => (pos < c.len()).then_some(pos),
        }
    }

    #[inline]
    pub fn last_live(&self) -> Option<usize> {
        match &self.storage {
            Storage::Set(s) => (0..s.entries.len())
                .rev()
                .find(|&i| s.entries[i].is_some()),
            Storage::Table(m) => m.last_live(),
            Storage::Record(c) => c.len().checked_sub(1),
        }
    }

    #[inline]
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        let set: &[Option<Entry>] = match &self.storage {
            Storage::Set(s) => &s.entries,
            _ => &[],
        };
        self.entries().into_iter().flat_map(Map::iter).chain(set.iter().flatten())
    }

    pub fn keys(&self) -> Vec<Value> {
        self.iter().map(|e| e.key.clone()).collect()
    }

    pub fn values(&self) -> Vec<Value> {
        self.iter().map(|e| e.val.clone()).collect()
    }

    #[inline]
    pub fn lookup(&self, hash: i64, key: &Value) -> Lookup {
        match &self.storage {
            Storage::Table(m) => m.lookup(hash as u64, |k| key_eq(k, key)),
            Storage::Set(s) => s.lookup(hash as u64, key),
            Storage::Record(c) => {
                if let Some(s) = record::exact_str(key) {
                    return c.find_str(hash, &s.s).map_or(Lookup::Missing, Lookup::Found);
                }
                // Restore the original probe order for custom equality.
                c.entries().lookup(hash as u64, |k| key_eq(k, key))
            }
        }
    }

    #[inline]
    pub fn find_str(&self, hash: i64, s: &str) -> Option<usize> {
        match &self.storage {
            Storage::Set(_) => None,
            Storage::Table(m) => record::find_str(m, hash, s),
            Storage::Record(c) => c.find_str(hash, s),
        }
    }

    /// Appends a key known to be absent.
    pub fn insert_new(&mut self, hash: i64, key: Value, val: Value) -> usize {
        self.version.0.set(0);
        let mask = self.watch.0.get();
        if mask != 0 && !self.is_set() {
            watch::dict_event(
                mask,
                self as *const PyDict as usize,
                DictEvent::Added,
                Some(&key),
                Some(&val),
            );
        }
        match &mut self.storage {
            Storage::Set(s) => s.insert(hash as u64, key, val),
            Storage::Record(c) if c.is_inline() => {
                if let Some(i) = c.append(hash, &key, &val) {
                    return i;
                }
                self.table_mut().insert_new(hash as u64, key, val)
            }
            _ => self.table_mut().insert_new(hash as u64, key, val),
        }
    }

    pub fn remove(&mut self, idx: usize) -> Option<Entry> {
        self.version.0.set(0);
        let mask = self.watch.0.get();
        if mask != 0 && !self.is_set() {
            if let Some(e) = self.get(idx) {
                watch::dict_event(
                    mask,
                    self as *const PyDict as usize,
                    DictEvent::Deleted,
                    Some(&e.key),
                    None,
                );
            }
        }
        match &mut self.storage {
            Storage::Set(s) => s.remove(idx),
            _ => self.table_mut().remove(idx),
        }
    }

    /// Empties the table and returns its former contents (so they can be released later).
    pub fn take_all(&mut self) -> PyDict {
        let fresh = if self.is_set() { Self::new_set() } else { Self::new() };
        std::mem::replace(self, fresh)
    }

    pub fn clear(&mut self) {
        let mask = self.watch.0.get();
        if mask != 0 && !self.is_set() {
            watch::dict_event(
                mask,
                self as *const PyDict as usize,
                DictEvent::Cleared,
                None,
                None,
            );
        }
        if !self.is_empty() {
            self.version.0.set(0);
        }
        match &mut self.storage {
            Storage::Set(s) => s.clear(),
            Storage::Table(m) => m.clear(),
            Storage::Record(_) => self.storage = Storage::default(),
        }
    }

    /// Mirrors CPython's `set_merge`; both tables must be sets.
    pub fn merge_set(&mut self, other: &PyDict) {
        let (Storage::Set(me), Storage::Set(other)) = (&mut self.storage, &other.storage) else {
            return;
        };
        if other.live == 0 {
            return;
        }
        self.version.0.set(0);
        me.merge(other);
    }
}

impl Drop for PyDict {
    fn drop(&mut self) {
        let mask = self.watch.0.get();
        if mask != 0 && !self.is_set() {
            watch::dict_event(
                mask,
                self as *const PyDict as usize,
                DictEvent::Deallocated,
                None,
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int_set(items: &[i64]) -> PyDict {
        let mut d = PyDict::new_set();
        for &i in items {
            if let Lookup::Missing = d.lookup(i, &Value::Int(i)) {
                d.insert_new(i, Value::Int(i), Value::None);
            }
        }
        d
    }

    fn order(d: &PyDict) -> Vec<i64> {
        d.iter()
            .map(|e| match e.key {
                Value::Int(i) => i,
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn set_iterates_small_ints_in_slot_order() {
        assert_eq!(order(&int_set(&[3, 1, 2])), vec![1, 2, 3]);
        assert_eq!(order(&int_set(&[5, 4, 3, 2, 1])), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn set_collisions_wrap_with_the_table_mask() {
        assert_eq!(order(&int_set(&[8, 1, 16])), vec![8, 1, 16]);
        assert_eq!(order(&int_set(&[16, 8, 1])), vec![16, 8, 1]);
    }

    #[test]
    fn set_resize_keeps_every_element_reachable() {
        let items: Vec<i64> = (0..200).map(|i| i * 37 % 1009).collect();
        let d = int_set(&items);
        assert_eq!(d.len(), 200);
        for &i in &items {
            assert!(matches!(d.lookup(i, &Value::Int(i)), Lookup::Found(_)));
        }
    }

    #[test]
    fn set_removal_leaves_probe_chains_intact() {
        let mut d = int_set(&[0, 8, 16, 24]);
        let Lookup::Found(slot) = d.lookup(8, &Value::Int(8)) else {
            panic!("missing")
        };
        assert!(d.remove(slot).is_some());
        assert!(matches!(d.lookup(8, &Value::Int(8)), Lookup::Missing));
        assert!(matches!(d.lookup(24, &Value::Int(24)), Lookup::Found(_)));
        assert_eq!(d.len(), 3);
        d.insert_new(8, Value::Int(8), Value::None);
        assert_eq!(d.len(), 4);
    }

    #[test]
    fn dict_keeps_insertion_order_across_deletes() {
        let mut d = PyDict::new();
        for i in 0..40 {
            d.insert_new(i, Value::Int(i), Value::Int(i * 2));
        }
        for i in (0..40).step_by(2) {
            if let Lookup::Found(ix) = d.lookup(i, &Value::Int(i)) {
                d.remove(ix);
            }
        }
        assert_eq!(
            order(&d),
            (0..40).filter(|i| i % 2 == 1).collect::<Vec<_>>()
        );
    }
}

