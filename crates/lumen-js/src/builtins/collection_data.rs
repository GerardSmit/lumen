//! Insertion-ordered collection storage for Map, Set, WeakMap and WeakSet: the language-neutral
//! `lumen_vm::table::OrderedMap` keyed by packed values, with JS's SameValueZero keys and
//! cursors that survive every mutation.

use crate::builtins::same_value_zero;
use crate::fasthash::FxHasher;
use crate::value::{Gc, JsPacked, PackedValue, Value};
use lumen_vm::table::{OrderedMap, Vacant};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CollectionKind {
    #[default]
    Map,
    Set,
    WeakMap,
    WeakSet,
}

impl CollectionKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Map => "Map",
            Self::Set => "Set",
            Self::WeakMap => "WeakMap",
            Self::WeakSet => "WeakSet",
        }
    }
}

/// What an entry holds next to its key. A Set entry's key doubles as its value, so Sets store
/// nothing else.
trait Payload: Sized {
    const KEY_ONLY: bool;
    fn new(value: Value) -> Self;
    fn set(&mut self, value: Value);
    /// Whether replacing it releases something.
    fn holds_handle(&self) -> bool;
    fn value<'a>(key: &'a PackedValue, payload: &'a Self) -> &'a PackedValue;
}

impl Payload for PackedValue {
    const KEY_ONLY: bool = false;
    fn new(value: Value) -> Self {
        PackedValue::pack(value)
    }
    fn set(&mut self, value: Value) {
        *self = PackedValue::pack(value);
    }
    fn holds_handle(&self) -> bool {
        self.needs_drop()
    }
    fn value<'a>(_: &'a PackedValue, payload: &'a Self) -> &'a PackedValue {
        payload
    }
}

impl Payload for () {
    const KEY_ONLY: bool = true;
    fn new(_: Value) -> Self {}
    fn set(&mut self, _: Value) {}
    fn holds_handle(&self) -> bool {
        false
    }
    fn value<'a>(key: &'a PackedValue, _: &'a Self) -> &'a PackedValue {
        key
    }
}

fn canonical_bits(key: &Value) -> u64 {
    match key {
        Value::Num(n) => lumen_vm::value::number_key(*n),
        _ => PackedValue::bits_of(key),
    }
}

fn same_key(stored: &PackedValue, bits: u64, key: &Value) -> bool {
    stored.bits() == bits
        || matches!(key, Value::Str(_) | Value::BigInt(_)) && same_value_zero(&stored.get(), key)
}

struct Table<P> {
    entries: OrderedMap<PackedValue, P>,
    /// If known, bounds containing every key, all of which are unsigned integers.
    integers: Option<(u32, u32)>,
}

enum Known {
    Absent,
    Member,
    Slot(usize),
}

impl<P> Default for Table<P> {
    fn default() -> Self {
        Self { entries: OrderedMap::new(), integers: None }
    }
}

impl<P: Payload> Table<P> {
    /// Deletion can leave the bounds wider than necessary. Distinct integer keys
    /// still fill the interval if its width equals the live count, in any order.
    #[inline(always)]
    fn integer(&self, n: f64) -> Option<Known> {
        let (low, high) = self.integers?;
        let Some(k) = integer_index(n).filter(|k| (low..=high).contains(k)) else { return Some(Known::Absent) };
        if P::KEY_ONLY && self.entries.len() as u64 == u64::from(high - low) + 1 {
            return Some(Known::Member);
        }
        // Sequential keys often occupy consecutive slots. Check the live key,
        // since insertion order, deletion and compaction can all change that.
        let slot = (k - low) as usize;
        (self.entries.get(slot)?.key.as_num() == Some(n)).then_some(Known::Slot(slot))
    }

    fn contains(&self, key: &Value) -> bool {
        if let Value::Num(n) = key {
            if let Some(hit) = self.integer(*n) { return !matches!(hit, Known::Absent); }
        }
        self.hashed(key).is_some()
    }

    fn lookup(&self, key: &Value) -> Option<&PackedValue> {
        if let Value::Num(n) = key {
            match self.integer(*n) {
                Some(Known::Absent) => return None,
                Some(Known::Slot(pos)) => return self.at(pos),
                _ => {}
            }
        }
        self.hashed(key)
    }

    #[inline]
    fn at(&self, pos: usize) -> Option<&PackedValue> {
        let entry = self.entries.get(pos)?;
        Some(P::value(&entry.key, &entry.val))
    }

    fn hashed(&self, key: &Value) -> Option<&PackedValue> {
        let bits = canonical_bits(key);
        let entry = self.entries
            .find_entry(key_hash(key), |stored| same_key(stored, bits, key))?;
        Some(P::value(&entry.key, &entry.val))
    }

    /// An existing payload to update (none for an existing Set member), or
    /// where to insert a new entry with its hash.
    #[inline]
    fn place(&mut self, key: &Value) -> Result<Option<&mut P>, (Vacant, u64)> {
        if let Value::Num(n) = key {
            match self.integer(*n) {
                Some(Known::Member) => return Ok(None),
                Some(Known::Slot(pos)) => return Ok(self.entries.val_mut(pos)),
                _ => {}
            }
        }
        let (hash, bits) = (key_hash(key), canonical_bits(key));
        match self.entries.find_or_vacant(hash, |stored| same_key(stored, bits, key)) {
            Ok(pos) => Ok(self.entries.val_mut(pos)),
            Err(vacant) => Err((vacant, hash)),
        }
    }

    #[inline]
    fn add(&mut self, (vacant, hash): (Vacant, u64), key: Value, value: Value) {
        self.integers = match &key {
            Value::Num(n) => integer_index(*n).and_then(|k| {
                if self.entries.is_empty() { return Some((k, k)); }
                self.integers.map(|(lo, hi)| (lo.min(k), hi.max(k)))
            }),
            _ => None,
        };
        self.entries.insert_vacant(vacant, hash, PackedValue::pack(key), P::new(value));
    }

    fn insert(&mut self, key: Value, value: Value) {
        match self.place(&key) {
            Ok(Some(payload)) => payload.set(value),
            Ok(None) => {}
            Err(at) => self.add(at, key, value),
        }
    }

    /// [`Self::insert`] of copies, unless that would release something: false then, with nothing
    /// changed.
    fn put(&mut self, key: &Value, value: &Value) -> bool {
        match self.place(key) {
            Ok(Some(payload)) if payload.holds_handle() => return false,
            Ok(Some(payload)) => payload.set(value.clone()),
            Ok(None) => {}
            Err(at) => self.add(at, key.clone(), value.clone()),
        }
        true
    }

    /// [`Self::word_at`] of a number, an object or a string as far as a few steps tell.
    #[inline(always)]
    fn word_near(&self, key: &PackedValue) -> Option<Option<u64>> {
        use crate::fasthash::hash_word;
        // SAFETY: a handle of that tag is a string.
        if let Some(text) = unsafe { key.handle::<crate::lstr::LStr>(crate::value::PACK_STR) } {
            let found = self.entries.find_near(|| text.known_hash().map(str_key_hash), |stored| stored.bits() == key.bits())?;
            // Another string there may have the same text, which only its hash rules out.
            return (found.is_some() || self.entries.is_indexed()).then(|| found.map(|entry| P::value(&entry.key, &entry.val).bits()));
        }
        let found = match key.as_num() {
            Some(n) => {
                match self.integer(n) {
                    Some(Known::Absent) => return Some(None),
                    Some(Known::Member) => return Some(Some(lumen_vm::value::number_key(n))),
                    Some(Known::Slot(pos)) => return Some(self.at(pos).map(PackedValue::bits)),
                    None => {}
                }
                let bits = lumen_vm::value::number_key(n);
                self.entries.find_near(|| hash_word(bits).map(|hash| near_integers(n, hash)), |stored| stored.bits() == bits)
            }
            None => {
                let at = key.obj_ptr()? as usize;
                self.entries.find_near(|| hash_word(at as u64), |stored| stored.bits() == key.bits())
            }
        }?;
        Some(found.map(|entry| P::value(&entry.key, &entry.val).bits()))
    }

    /// The word of the value at the key of the word `key`.
    #[inline(always)]
    fn word_at(&self, key: &PackedValue) -> Option<u64> {
        let (hash, bits) = word_hash(key)?;
        let entry = self.entries.find_entry(hash, |stored| stored.bits() == bits)?;
        Some(P::value(&entry.key, &entry.val).bits())
    }

    fn remove(&mut self, key: &Value) -> bool {
        let bits = canonical_bits(key);
        let Some(entry) = self.entries
            .find_remove(key_hash(key), |stored| same_key(stored, bits, key))
        else {
            return false;
        };
        drop(entry);
        self.entries.shrink_if_sparse();
        true
    }

    #[inline]
    fn next(&self, cursor: &mut u64) -> Option<(&PackedValue, &PackedValue)> {
        let (_, entry) = self.entries.next_from_cursor(cursor)?;
        Some((&entry.key, P::value(&entry.key, &entry.val)))
    }

    fn iter(&self) -> impl Iterator<Item = (&PackedValue, &PackedValue)> {
        self.entries.iter().map(|e| (&e.key, P::value(&e.key, &e.val)))
    }

    fn clear(&mut self) {
        self.integers = None;
        drop(self.entries.take_all());
    }
}

enum Store {
    Pairs(Table<PackedValue>),
    Keys(Table<()>),
}

macro_rules! table {
    ($store:expr, $table:ident => $body:expr) => {
        match $store {
            Store::Pairs($table) => $body,
            Store::Keys($table) => $body,
        }
    };
}

/// A [`CollectionData`] of its own that never moves.
pub(crate) struct Entries(std::ptr::NonNull<CollectionData>);

impl Entries {
    pub(crate) fn at(&self) -> std::ptr::NonNull<CollectionData> {
        self.0
    }
}

impl From<CollectionData> for Entries {
    fn from(data: CollectionData) -> Self {
        Self(std::ptr::NonNull::from(Box::leak(Box::new(data))))
    }
}

impl Default for Entries {
    fn default() -> Self {
        CollectionData::default().into()
    }
}

impl std::ops::Deref for Entries {
    type Target = CollectionData;
    fn deref(&self) -> &CollectionData {
        // SAFETY: it is this one's until the drop below.
        unsafe { self.0.as_ref() }
    }
}

impl std::ops::DerefMut for Entries {
    fn deref_mut(&mut self) -> &mut CollectionData {
        // SAFETY: as above.
        unsafe { self.0.as_mut() }
    }
}

impl Drop for Entries {
    fn drop(&mut self) {
        // SAFETY: it came from a box.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

pub(crate) struct CollectionData {
    kind: CollectionKind,
    store: Store,
}

/// Where compiled code finds the entries of a [`CollectionData`], in bytes from its start.
#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
pub(crate) struct EntriesAt {
    /// The byte that tells what it is, and that byte for a Set.
    pub(crate) kind: i32,
    pub(crate) set: u8,
    /// The pointer to the entries, and how many positions there are.
    pub(crate) entries: (i32, i32),
    /// The sequence number of the first position.
    pub(crate) first: i32,
    /// The pointer to how far the number of each position is from that, and how many there are: none
    /// while they count up from it.
    pub(crate) gaps: (i32, i32),
    /// The number after the last one a loop was at, and its position.
    pub(crate) hint: (i32, i32),
}

#[cfg(feature = "jit")]
impl EntriesAt {
    /// None when Maps and Sets keep them at different places.
    pub(crate) fn get() -> Option<EntriesAt> {
        static AT: std::sync::OnceLock<Option<EntriesAt>> = std::sync::OnceLock::new();
        *AT.get_or_init(|| {
            fn at<P>(data: &CollectionData, map: &OrderedMap<PackedValue, P>) -> [usize; 5] {
                let map = std::ptr::from_ref(map) as usize - std::ptr::from_ref(data) as usize;
                let (first, gaps) = OrderedMap::<PackedValue, P>::CURSOR_OFFSETS;
                let (number, position) = OrderedMap::<PackedValue, P>::HINT_OFFSETS;
                [OrderedMap::<PackedValue, P>::ENTRIES_OFFSET, first, gaps, number, position].map(|at| map + at)
            }
            let of = |kind| {
                let data = CollectionData::new(kind);
                table!(&data.store, t => at(&data, &t.entries))
            };
            let all = of(CollectionKind::Map);
            if all != of(CollectionKind::Set) {
                return None;
            }
            let [entries, first, gaps, number, position] = all.map(|x| x as i32);
            let (ptr, len) = lumen_vm::bytecode::jit::vec_layout();
            Some(EntriesAt {
                kind: CollectionData::KIND_OFFSET,
                set: CollectionKind::Set as u8,
                entries: (entries + ptr, entries + len),
                first,
                gaps: (gaps + ptr, gaps + len),
                hint: (number, position),
            })
        })
    }
}

impl Default for CollectionData {
    fn default() -> Self {
        Self::new(CollectionKind::Map)
    }
}

enum Iter<A, B> {
    Pairs(A),
    Keys(B),
}

impl<T, A: Iterator<Item = T>, B: Iterator<Item = T>> Iterator for Iter<A, B> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        match self {
            Self::Pairs(it) => it.next(),
            Self::Keys(it) => it.next(),
        }
    }
}

impl CollectionData {
    /// Where the byte is that tells what it is.
    #[cfg(feature = "jit")]
    pub(crate) const KIND_OFFSET: i32 = std::mem::offset_of!(CollectionData, kind) as i32;

    pub(crate) fn new(kind: CollectionKind) -> Self {
        let store = match kind {
            CollectionKind::Set | CollectionKind::WeakSet => Store::Keys(Table::default()),
            CollectionKind::Map | CollectionKind::WeakMap => Store::Pairs(Table::default()),
        };
        Self { kind, store }
    }

    pub(crate) fn kind(&self) -> CollectionKind {
        self.kind
    }

    /// Whether entries hold a value apart from the key (false for Sets).
    pub(crate) fn has_values(&self) -> bool {
        matches!(self.store, Store::Pairs(_))
    }

    pub(crate) fn len(&self) -> usize {
        table!(&self.store, t => t.entries.len())
    }

    /// The next live entry at or after `cursor`, advancing it. Cursors are opaque positions
    /// that stay valid across every mutation of the collection; an iteration starts at 0.
    #[inline]
    pub(crate) fn next(&self, cursor: &mut u64) -> Option<(&PackedValue, &PackedValue)> {
        table!(&self.store, t => t.next(cursor))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&PackedValue, &PackedValue)> {
        match &self.store {
            Store::Pairs(t) => Iter::Pairs(t.iter()),
            Store::Keys(t) => Iter::Keys(t.iter()),
        }
    }

    pub(crate) fn lookup(&self, key: &Value) -> Option<Value> {
        table!(&self.store, t => t.lookup(key).map(PackedValue::unpack))
    }

    /// The word of the value at the key of the word `key`, which the entry keeps (the key itself in
    /// a Set).
    #[inline(always)]
    pub(crate) fn word_at(&self, key: &PackedValue) -> Option<u64> {
        if simple_key(key) {
            return table!(&self.store, t => t.word_at(key));
        }
        let key = key.get();
        table!(&self.store, t => t.lookup(&key).map(PackedValue::bits))
    }

    /// [`Self::word_at`] of a collection that is one of pairs or not, where a few steps tell what it is:
    /// `None` when they do not.
    #[inline(always)]
    pub(crate) fn word_near(&self, pairs: bool, key: &PackedValue) -> Option<Option<u64>> {
        match &self.store {
            Store::Pairs(t) if pairs => t.word_near(key),
            Store::Keys(t) if !pairs => t.word_near(key),
            _ => None,
        }
    }

    /// [`Self::insert`] of copies, for a Set only `key`, unless that would release something: false
    /// then, with nothing changed.
    pub(crate) fn put(&mut self, key: &Value, value: &Value) -> bool {
        let key = match key {
            Value::Num(n) if *n == 0.0 => &Value::Num(0.0),
            Value::Empty => return false,
            other => other,
        };
        table!(&mut self.store, t => t.put(key, value))
    }

    pub(crate) fn contains(&self, key: &Value) -> bool {
        table!(&self.store, t => t.contains(key))
    }

    /// A native DOMString-set lookup using the same seeded hash as JS Set.
    #[cfg(feature = "embed")]
    pub(crate) fn contains_string(&self, key: &str) -> bool {
        let hash = str_key_hash(lumen_vm::string::StrCore::hash_of(key.as_bytes()));
        table!(&self.store, t => t.entries.find(hash, |stored| {
            matches!(&*stored.get(), Value::Str(value) if value.as_str() == key)
        }).is_some())
    }

    /// Make room for `more` entries.
    pub(crate) fn reserve(&mut self, more: usize) {
        table!(&mut self.store, t => t.entries.reserve(more))
    }

    pub(crate) fn insert(&mut self, key: Value, value: Value) {
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Collections);
        let key = match key {
            Value::Num(n) if n == 0.0 => Value::Num(0.0),
            // An empty key would pack to the tombstone marker.
            Value::Empty => Value::Undefined,
            other => other,
        };
        table!(&mut self.store, t => t.insert(key, value))
    }

    pub(crate) fn remove(&mut self, key: &Value) -> bool {
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Collections);
        table!(&mut self.store, t => t.remove(key))
    }

    pub(crate) fn clear(&mut self) {
        table!(&mut self.store, t => t.clear())
    }

    #[cfg(test)]
    fn slots(&self) -> usize {
        table!(&self.store, t => t.entries.slots())
    }

    #[cfg(test)]
    fn next_owned(&self, cursor: &mut u64) -> Option<(Value, Value)> {
        self.next(cursor).map(|(k, v)| (k.unpack(), v.unpack()))
    }

    #[cfg(test)]
    fn owned(&self) -> Vec<(Value, Value)> {
        self.iter().map(|(k, v)| (k.unpack(), v.unpack())).collect()
    }
}

impl FromIterator<(Value, Value)> for CollectionData {
    fn from_iter<T: IntoIterator<Item = (Value, Value)>>(iter: T) -> Self {
        let mut data = Self::default();
        for (key, value) in iter {
            data.insert(key, value);
        }
        data
    }
}

/// A string key's table hash from its cached (seeded) string hash, spread over the probe and
/// tag bits.
#[inline]
fn str_key_hash(cached: u32) -> u64 {
    u64::from(cached).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Whether [`word_hash`] knows the word `key`.
#[inline(always)]
fn simple_key(key: &PackedValue) -> bool {
    key.as_num().is_some() || key.obj_ptr().is_some()
}

/// The hash of the number or object `key` and the one word that a stored key equal to it has.
#[inline(always)]
fn word_hash(key: &PackedValue) -> Option<(u64, u64)> {
    match (key.as_num(), key.obj_ptr()) {
        (Some(n), _) => Some((number_hash(n), lumen_vm::value::number_key(n))),
        (_, Some(o)) => Some((address_hash(o as usize), key.bits())),
        _ => None,
    }
}

#[inline(always)]
fn number_hash(n: f64) -> u64 {
    let mut hash = FxHasher::default();
    hash.write_u64(lumen_vm::value::number_key(n));
    near_integers(n, hash.finish())
}

#[inline(always)]
fn integer_index(n: f64) -> Option<u32> {
    /// An integer below 2^52 is in the lowest bits of its sum with this.
    const INTEGER_BITS: f64 = 4_503_599_627_370_496.0;
    let index = (n + INTEGER_BITS).to_bits() as u32;
    (f64::from(index) == n).then_some(index)
}

/// The hash of the number `n` in a collection, of the one `hash` that its key has.
#[inline(always)]
fn near_integers(n: f64, hash: u64) -> u64 {
    if let Some(index) = integer_index(n) {
        // Nearby integers land in nearby index slots (cache locality for ids and counters); the
        // seeded upper half still diverges every longer probe sequence.
        return hash & !0xFFFF_FFFF | u64::from(index);
    }
    hash
}

#[inline(always)]
fn address_hash(at: usize) -> u64 {
    let mut hash = FxHasher::default();
    hash.write_usize(at);
    hash.finish()
}

fn key_hash(key: &Value) -> u64 {
    if let Value::Str(v) = key {
        return str_key_hash(v.cached_hash());
    }
    // Seeded (see `fasthash`), so scripts cannot precompute colliding keys. Keys of different
    // types may share a hash input; `same_key` tells them apart.
    let mut hash = FxHasher::default();
    match key {
        Value::Str(_) => unreachable!(),
        Value::Num(n) => return number_hash(*n),
        Value::Obj(v) => return address_hash(Gc::as_ptr(v) as usize),
        Value::Sym(v) => hash.write_usize(Rc::as_ptr(v) as usize),
        Value::Bool(v) => hash.write_u64(*v as u64),
        Value::BigInt(v) => v.hash(&mut hash),
        Value::Undefined | Value::Empty | Value::Null => {}
    }
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::{CollectionData, CollectionKind, PackedValue, key_hash};
    use crate::fasthash::tests::{OldFx, old_colliding_keys};
    use crate::value::{Object, Value};
    use std::hash::{Hash, Hasher};
    use std::time::{Duration, Instant};

    fn time_inserts(keys: &[Value]) -> Duration {
        let start = Instant::now();
        let mut data = CollectionData::default();
        for k in keys {
            data.insert(k.clone(), Value::Undefined);
        }
        for k in keys {
            assert!(data.contains(k));
        }
        assert_eq!(data.len(), keys.len());
        start.elapsed()
    }

    #[test]
    fn string_keys_colliding_under_the_old_hash_insert_in_linear_time() {
        // The old key hash began with the discriminant, then `Hash for str`.
        let mut prefix = OldFx::default();
        std::mem::discriminant(&Value::str("")).hash(&mut prefix);
        let hostile: Vec<Value> = old_colliding_keys(&prefix, 20_000)
            .iter()
            .map(|k| Value::str(k.as_str()))
            .collect();
        let old_digest = |k: &Value| {
            let mut h = OldFx::default();
            std::mem::discriminant(k).hash(&mut h);
            let Value::Str(s) = k else { unreachable!() };
            s.as_str().hash(&mut h);
            h.finish()
        };
        assert!(
            hostile
                .iter()
                .all(|k| old_digest(k) == old_digest(&hostile[0]))
        );
        let benign: Vec<Value> = (0..hostile.len())
            .map(|i| Value::str(format!("benign-key-{i:05}").as_str()))
            .collect();
        let (hostile, benign) = (time_inserts(&hostile), time_inserts(&benign));
        assert!(
            hostile < benign * 20 + Duration::from_millis(50),
            "hostile {hostile:?} vs benign {benign:?}"
        );
    }

    #[test]
    fn colliding_keys_remain_distinct_through_updates_and_deletes() {
        // `true` and the smallest denormal both hash the word 1.
        let text = Value::Bool(true);
        let number = Value::Num(f64::from_bits(1));
        assert_eq!(key_hash(&number), key_hash(&text));
        let mut data = CollectionData::default();
        data.insert(text.clone(), Value::Num(1.0));
        data.insert(number.clone(), Value::Num(2.0));
        data.insert(text.clone(), Value::Num(3.0));
        assert_eq!(data.len(), 2);
        assert!(matches!(data.lookup(&text), Some(Value::Num(3.0))));
        assert!(matches!(data.lookup(&number), Some(Value::Num(2.0))));
        assert!(data.remove(&text));
        assert!(!data.contains(&text));
        assert!(data.contains(&number));
        data.insert(text.clone(), Value::Num(4.0));
        assert!(data.remove(&number));
        assert!(matches!(data.lookup(&text), Some(Value::Num(4.0))));
    }

    #[test]
    fn nan_payloads_and_signed_zero_share_entries() {
        let mut data = CollectionData::default();
        data.insert(Value::Num(-0.0), Value::Num(1.0));
        data.insert(Value::Num(0.0), Value::Num(2.0));
        data.insert(Value::Num(f64::NAN), Value::Num(3.0));
        let other_nan = Value::Num(f64::from_bits(0xfff8_0000_0000_0042));
        data.insert(other_nan.clone(), Value::Num(4.0));
        assert_eq!(data.len(), 2);
        assert!(
            matches!(data.owned().into_iter().next(), Some((Value::Num(n), _)) if n.to_bits() == 0)
        );
        assert!(matches!(
            data.lookup(&Value::Num(f64::NAN)),
            Some(Value::Num(4.0))
        ));
        assert!(data.remove(&other_nan));
        assert!(data.remove(&Value::Num(-0.0)));
        assert_eq!(data.len(), 0);
    }

    #[test]
    fn integer_probes_agree_with_hashing_through_gaps_and_reordering() {
        fn check(data: &CollectionData, n: f64) {
            let key = Value::Num(n);
            let packed = PackedValue::pack(key.clone());
            let full = data.word_at(&packed);
            if let Some(near) = data.word_near(data.has_values(), &packed) {
                assert_eq!(near, full, "key {n}");
            }
            assert_eq!(data.contains(&key), full.is_some(), "key {n}");
            assert_eq!(data.lookup(&key).map(|v| PackedValue::pack(v).bits()), full, "key {n}");
        }
        for kind in [CollectionKind::Set, CollectionKind::Map] {
            let mut data = CollectionData::new(kind);
            for base in [0, 27, u32::MAX - 63] {
                let key = |k: u32| Value::Num(f64::from(base + k));
                for k in 0..64 {
                    let at = if kind == CollectionKind::Set { (k * 17) % 64 } else { k };
                    data.insert(key(at), Value::Num(f64::from(k)));
                }
                for k in 0..64 {
                    let packed = PackedValue::pack(key(k));
                    assert!(matches!(data.word_near(data.has_values(), &packed), Some(Some(_))));
                    assert!(data.put(&key(k), &Value::Num(-1.0)));
                    check(&data, f64::from(base + k));
                }
                assert_eq!(data.len(), 64);
                for n in [-0.0, -1.0, 0.25, f64::NAN, f64::INFINITY, f64::from(u32::MAX) + 1.0] {
                    check(&data, n);
                }
                for k in (0..64).step_by(2) { assert!(data.remove(&key(k))); }
                data.reserve(512);
                for k in 0..64 { check(&data, f64::from(base + k)); }
                for k in (0..64).step_by(2).rev() { assert!(data.put(&key(k), &Value::Num(9.0))); }
                for k in 0..64 { check(&data, f64::from(base + k)); }
                assert!(data.remove(&key(5)));
                data.insert(Value::str("five"), Value::Null);
                check(&data, f64::from(base + 5));
                assert!(data.put(&Value::Num(1.25), &Value::Null));
                check(&data, 1.25);
                data.clear();
                check(&data, f64::from(base));
            }
        }
    }

    #[test]
    fn integer_slot_updates_keep_the_release_guard_and_set_key() {
        let mut map = CollectionData::new(CollectionKind::Map);
        let object = Object::new(None);
        map.insert(Value::Num(12.0), Value::Obj(object.clone()));
        assert!(!map.put(&Value::Num(12.0), &Value::Null));
        assert_eq!(crate::value::Gc::strong_count(&object), 2);
        map.insert(Value::Num(12.0), Value::Null);
        assert_eq!(crate::value::Gc::strong_count(&object), 1);
        let mut set = CollectionData::new(CollectionKind::Set);
        for n in [1.0, -0.0, 0.0, 1.0] { assert!(set.put(&Value::Num(n), &Value::Undefined)); }
        assert_eq!(set.len(), 2);
        let (key, value) = set.iter().nth(1).unwrap();
        assert_eq!((key.bits(), value.bits()), (0, 0));
        set.insert(Value::Num(f64::from(u32::MAX)), Value::Undefined);
        assert!(!set.contains(&Value::Num(2.0)));
    }

    #[test]
    fn clear_releases_entries_without_invalidating_cursors() {
        let mut data = CollectionData::default();
        let key = Object::new(None);
        let value = Object::new(None);
        data.insert(Value::Obj(key.clone()), Value::Obj(value.clone()));
        let mut cursor = 0;
        assert!(data.next_owned(&mut cursor).is_some());
        data.clear();
        assert_eq!(crate::value::Gc::strong_count(&key), 1);
        assert_eq!(crate::value::Gc::strong_count(&value), 1);
        assert!(data.slots() == 0);
        data.insert(Value::Num(42.0), Value::Undefined);
        assert!(matches!(
            data.next_owned(&mut cursor),
            Some((Value::Num(42.0), _))
        ));
        // An iterator created before clear but never started sees the new entry too.
        assert!(matches!(
            data.next_owned(&mut 0),
            Some((Value::Num(42.0), _))
        ));
    }

    #[test]
    fn delete_releases_references_and_reinsertion_appends() {
        let mut data = CollectionData::default();
        let key = Object::new(None);
        let value = Object::new(None);
        data.insert(Value::Obj(key.clone()), Value::Obj(value.clone()));
        data.insert(Value::Num(1.0), Value::Undefined);
        assert!(data.remove(&Value::Obj(key.clone())));
        assert_eq!(crate::value::Gc::strong_count(&key), 1);
        assert_eq!(crate::value::Gc::strong_count(&value), 1);
        data.insert(Value::Obj(key.clone()), Value::Undefined);
        let mut cursor = 0;
        assert!(matches!(
            data.next_owned(&mut cursor),
            Some((Value::Num(1.0), _))
        ));
        assert!(
            matches!(data.next_owned(&mut cursor), Some((Value::Obj(o), _)) if crate::value::Gc::ptr_eq(&o, &key))
        );
        assert!(data.next_owned(&mut cursor).is_none());
    }
    #[test]
    fn weak_deletion_churn_does_not_accumulate_vacant_slots() {
        let mut data = CollectionData::default();
        let stable = Object::new(None);
        data.insert(Value::Obj(stable.clone()), Value::Num(42.0));
        for _ in 0..1000 {
            let temporary = Value::Obj(Object::new(None));
            data.insert(temporary.clone(), Value::Undefined);
            assert!(data.remove(&temporary));
            assert!(!data.contains(&temporary));
        }
        assert!(data.slots() <= 7);
        assert!(matches!(
            data.lookup(&Value::Obj(stable)),
            Some(Value::Num(42.0))
        ));
    }
}
