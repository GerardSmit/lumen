//! Insertion-ordered collection storage for Map, Set, WeakMap and WeakSet: the language-neutral
//! `lumen_vm::table::OrderedMap` keyed by packed values, with JS's SameValueZero keys and
//! cursors that survive every mutation.

use crate::builtins::same_value_zero;
use crate::fasthash::FxHasher;
#[cfg(any(feature = "jit", test))]
use crate::value::JsPacked;
use crate::value::{Gc, PackedValue, Value};
use lumen_vm::table::OrderedMap;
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
    fn new(value: Value) -> Self;
    #[cfg(any(feature = "jit", test))]
    fn copy_word(value: &PackedValue) -> Self;
    /// Whether replacing it releases something.
    #[cfg(any(feature = "jit", test))]
    fn holds_handle(&self) -> bool;
    fn value<'a>(key: &'a PackedValue, payload: &'a Self) -> &'a PackedValue;
}

impl Payload for PackedValue {
    fn new(value: Value) -> Self {
        PackedValue::pack(value)
    }
    #[cfg(any(feature = "jit", test))]
    fn copy_word(value: &PackedValue) -> Self {
        value.clone()
    }
    #[cfg(any(feature = "jit", test))]
    fn holds_handle(&self) -> bool {
        self.needs_drop()
    }
    fn value<'a>(_: &'a PackedValue, payload: &'a Self) -> &'a PackedValue {
        payload
    }
}

impl Payload for () {
    fn new(_: Value) -> Self {}
    #[cfg(any(feature = "jit", test))]
    fn copy_word(_: &PackedValue) -> Self {}
    #[cfg(any(feature = "jit", test))]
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

struct Table<P>(OrderedMap<PackedValue, P>);

impl<P> Default for Table<P> {
    fn default() -> Self {
        Self(OrderedMap::new())
    }
}

impl<P: Payload> Table<P> {
    fn find(&self, key: &Value) -> Option<usize> {
        let bits = canonical_bits(key);
        self.0
            .find(key_hash(key), |stored| same_key(stored, bits, key))
    }

    fn lookup(&self, key: &Value) -> Option<&PackedValue> {
        let bits = canonical_bits(key);
        let entry = self
            .0
            .find_entry(key_hash(key), |stored| same_key(stored, bits, key))?;
        Some(P::value(&entry.key, &entry.val))
    }

    fn insert(&mut self, key: Value, value: Value) {
        let hash = key_hash(&key);
        let bits = canonical_bits(&key);
        match self
            .0
            .find_or_vacant(hash, |stored| same_key(stored, bits, &key))
        {
            Ok(pos) => {
                if let Some(payload) = self.0.val_mut(pos) {
                    *payload = P::new(value);
                }
            }
            Err(vacant) => {
                self.0
                    .insert_vacant(vacant, hash, PackedValue::pack(key), P::new(value));
            }
        }
    }

    /// Keep a JIT argument packed through the probe. Only the new entry needs a
    /// count for its key. A Set never needs a second count for the value.
    #[cfg(any(feature = "jit", test))]
    #[inline]
    fn put(&mut self, key: &PackedValue, value: &PackedValue) -> bool {
        let (hash, place) = if let Some((bits, hash)) = word_key(key) {
            let hash = hash();
            (hash, self.0.find_or_vacant(hash, |stored| stored.bits() == bits))
        } else {
            let view = key.get();
            let hash = key_hash(&view);
            (hash, self.0.find_or_vacant(hash, |stored| same_key(stored, key.bits(), &view)))
        };
        match place {
            Ok(pos) => {
                let Some(payload) = self.0.val_mut(pos) else { return false };
                if payload.holds_handle() {
                    return false;
                }
                *payload = P::copy_word(value);
            }
            Err(vacant) => {
                let key = if key.bits() == (-0.0f64).to_bits() {
                    PackedValue::pack(Value::Num(0.0))
                } else {
                    key.clone()
                };
                self.0.insert_vacant(vacant, hash, key, P::copy_word(value));
            }
        }
        true
    }

    /// Probe all groups with the same hash. A full first group is common even
    /// for a miss, and is no reason to unpack the key and start again.
    #[cfg(any(feature = "jit", test))]
    #[inline(always)]
    fn word_at(&self, key: &PackedValue) -> Option<u64> {
        let Some((bits, hash)) = word_key(key) else {
            return self.other_word_at(key);
        };
        let entry = if self.0.is_indexed() {
            self.0.find_entry(hash(), |stored| stored.bits() == bits)?
        } else {
            self.0.iter().find(|e| e.key.bits() == bits)?
        };
        Some(P::value(&entry.key, &entry.val).bits())
    }

    /// `word_at` for keys that take more than a comparison of words.
    #[cfg(any(feature = "jit", test))]
    #[inline(never)]
    fn other_word_at(&self, key: &PackedValue) -> Option<u64> {
        self.lookup(&key.get()).map(PackedValue::bits)
    }

    fn remove(&mut self, key: &Value) -> bool {
        let bits = canonical_bits(key);
        self.remove_matching(key_hash(key), |stored| same_key(stored, bits, key))
    }

    #[inline]
    fn remove_matching(&mut self, hash: u64, matches: impl FnMut(&PackedValue) -> bool) -> bool {
        let Some(entry) = self.0.find_remove(hash, matches) else {
            return false;
        };
        drop(entry);
        self.0.shrink_if_sparse();
        true
    }

    #[inline]
    fn next(&self, cursor: &mut u64) -> Option<(&PackedValue, &PackedValue)> {
        let (_, entry) = self.0.next_from_cursor(cursor)?;
        Some((&entry.key, P::value(&entry.key, &entry.val)))
    }

    fn iter(&self) -> impl Iterator<Item = (&PackedValue, &PackedValue)> {
        self.0.iter().map(|e| (&e.key, P::value(&e.key, &e.val)))
    }

    fn clear(&mut self) {
        drop(self.0.take_all());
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
#[repr(transparent)]
pub(crate) struct Entries(std::ptr::NonNull<CollectionData>);

impl Entries {
    #[inline(always)]
    pub(crate) fn at(&self) -> std::ptr::NonNull<CollectionData> {
        self.0
    }
}

impl From<CollectionData> for Entries {
    fn from(data: CollectionData) -> Self {
        Self(std::ptr::NonNull::from(Box::leak(Box::new(data))))
    }
}

impl Clone for Entries {
    fn clone(&self) -> Self {
        let mut copy = CollectionData::new(self.kind);
        self.iter().for_each(|(k, v)| {
            copy.insert(k.unpack(), v.unpack());
        });
        copy.into()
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
    /// The `lumen_vm::table::ordered_map::Places`.
    pub(crate) places: i32,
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
            fn at<P>(data: &CollectionData, map: &OrderedMap<PackedValue, P>) -> [usize; 6] {
                let map = std::ptr::from_ref(map) as usize - std::ptr::from_ref(data) as usize;
                let (first, gaps) = OrderedMap::<PackedValue, P>::CURSOR_OFFSETS;
                let (number, position) = OrderedMap::<PackedValue, P>::HINT_OFFSETS;
                [OrderedMap::<PackedValue, P>::PLACES_OFFSET, OrderedMap::<PackedValue, P>::ENTRIES_OFFSET, first, gaps, number, position].map(|at| map + at)
            }
            let of = |kind| {
                let data = CollectionData::new(kind);
                table!(&data.store, t => at(&data, &t.0))
            };
            let all = of(CollectionKind::Map);
            if all != of(CollectionKind::Set) {
                return None;
            }
            let [places, entries, first, gaps, number, position] = all.map(|x| x as i32);
            let (ptr, len) = lumen_vm::bytecode::jit::vec_layout();
            Some(EntriesAt {
                kind: CollectionData::KIND_OFFSET,
                set: CollectionKind::Set as u8,
                places,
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
    /// Every object that these entries hold a reference to, once for each. The key of a Set's entry is its
    /// value as well.
    pub(crate) fn each_object(&self, mut f: impl FnMut(&Gc)) {
        let values = self.has_values();
        for (k, v) in self.iter() {
            if let Value::Obj(o) = &*k.get() {
                f(o);
            }
            if let (true, Value::Obj(o)) = (values, &*v.get()) {
                f(o);
            }
        }
    }

    pub(crate) fn is_weak(&self) -> bool {
        matches!(self.kind, CollectionKind::WeakMap | CollectionKind::WeakSet)
    }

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
        table!(&self.store, t => t.0.len())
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

    /// The number that cursors tell the next new entry by. That of one which [`CollectionData::next`] gave is
    /// one less than the cursor after it.
    #[cfg(all(feature = "compiler", feature = "embed"))]
    pub(crate) fn next_number(&self) -> u64 {
        table!(&self.store, t => t.0.next_number())
    }

    /// Have the next new entry get `number`, unless there are later ones already.
    #[cfg(all(feature = "compiler", feature = "embed"))]
    pub(crate) fn skip_to(&mut self, number: u64) {
        table!(&mut self.store, t => t.0.skip_to(number))
    }

    pub(crate) fn lookup(&self, key: &Value) -> Option<Value> {
        table!(&self.store, t => t.lookup(key).map(PackedValue::unpack))
    }

    /// The word of the value at the key of the word `key`, which the entry keeps (the key itself in
    /// a Set).
    #[cfg(any(feature = "jit", test))]
    #[inline(always)]
    pub(crate) fn word_at(&self, key: &PackedValue) -> Option<u64> {
        table!(&self.store, t => t.word_at(key))
    }

    /// Insert copies unless that would release an old value under a JIT borrow.
    #[cfg(any(feature = "jit", test))]
    #[inline]
    pub(crate) fn put_words(&mut self, key: &PackedValue, value: &PackedValue) -> bool {
        if key.is_hole() {
            return false;
        }
        table!(&mut self.store, t => t.put(key, value))
    }

    #[cfg(test)]
    fn put(&mut self, key: &Value, value: &Value) -> bool {
        self.put_words(&PackedValue::pack(key.clone()), &PackedValue::pack(value.clone()))
    }

    pub(crate) fn contains(&self, key: &Value) -> bool {
        table!(&self.store, t => t.find(key).is_some())
    }

    /// A native DOMString-set lookup using the same seeded hash as JS Set.
    #[cfg(feature = "embed")]
    pub(crate) fn contains_string(&self, key: &str) -> bool {
        let hash = str_key_hash(lumen_vm::string::StrCore::hash_of(key.as_bytes()));
        table!(&self.store, t => t.0.find(hash, |stored| {
            matches!(&*stored.get(), Value::Str(value) if value.as_str() == key)
        }).is_some())
    }

    /// Make room for `more` entries.
    pub(crate) fn reserve(&mut self, more: usize) {
        table!(&mut self.store, t => t.0.reserve(more))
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

    #[cfg(any(feature = "jit", test))]
    #[inline]
    pub(crate) fn remove_word(&mut self, key: &PackedValue) -> bool {
        let Some((bits, hash)) = word_key(key) else { return self.remove(&key.get()) };
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Collections);
        table!(&mut self.store, t => t.remove_matching(hash(), |stored| stored.bits() == bits))
    }

    pub(crate) fn clear(&mut self) {
        table!(&mut self.store, t => t.clear())
    }

    #[cfg(test)]
    fn slots(&self) -> usize {
        table!(&self.store, t => t.0.slots())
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
    u64::from(cached).wrapping_mul(STR_KEY_SPREAD)
}

pub(crate) const STR_KEY_SPREAD: u64 = 0x9E37_79B9_7F4A_7C15;

/// Equality of numbers and object identities is a word comparison. Delay
/// hashing so that a linear table still needs no hash for those reads.
#[cfg(any(feature = "jit", test))]
#[inline(always)]
fn word_key(key: &PackedValue) -> Option<(u64, impl FnOnce() -> u64)> {
    let (bits, input) = match key.as_num() {
        Some(n) => {
            let bits = lumen_vm::value::number_key(n);
            (bits, bits)
        }
        None => (key.bits(), key.obj_ptr()? as usize as u64),
    };
    Some((bits, move || hash_bits(input)))
}

#[inline(always)]
fn hash_bits(bits: u64) -> u64 {
    let mut hash = FxHasher::default();
    hash.write_u64(bits);
    hash.finish()
}

#[inline(always)]
fn number_hash(n: f64) -> u64 {
    hash_bits(lumen_vm::value::number_key(n))
}

fn key_hash(key: &Value) -> u64 {
    // Seeded (see `fasthash`), so scripts cannot precompute colliding keys. Keys of different
    // types may share a hash input; `same_key` tells them apart.
    match key {
        Value::Str(v) => str_key_hash(v.cached_hash()),
        Value::Num(n) => number_hash(*n),
        Value::Obj(v) => hash_bits(Gc::as_ptr(v) as usize as u64),
        Value::Sym(v) => hash_bits(Rc::as_ptr(v) as usize as u64),
        Value::Bool(v) => hash_bits(*v as u64),
        Value::BigInt(v) => {
            let mut hash = FxHasher::default();
            v.hash(&mut hash);
            hash.finish()
        }
        Value::Undefined | Value::Empty | Value::Null => FxHasher::default().finish(),
    }
}

#[cfg(test)]
mod tests {
    use super::{CollectionData, CollectionKind, PackedValue, key_hash, number_hash};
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
    fn evenly_spaced_numbers_begin_all_over_the_index() {
        const GROUPS: usize = 2048;
        for space in [1.0, 8.0, 64.0, 4096.0, 65_536.0, 1_048_576.0, 0.5] {
            let mut keys = [0u32; GROUPS];
            for i in 0..4 * GROUPS as u32 {
                keys[number_hash(f64::from(i) * space) as usize / 8 % GROUPS] += 1;
            }
            // Four each on average, as many as a group has room for in few.
            assert!(keys.iter().max() < Some(&32), "{space}");
        }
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
                    assert!(data.word_at(&packed).is_some());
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
    fn packed_removals_release_the_entry_once_and_keep_the_cursor() {
        let object = Object::new(None);
        for kind in [CollectionKind::Set, CollectionKind::Map] {
            let mut data = CollectionData::new(kind);
            data.insert(Value::Num(0.0), Value::Obj(object.clone()));
            data.insert(Value::Obj(object.clone()), Value::Null);
            data.insert(Value::Num(f64::NAN), Value::Null);
            let mut at = 0;
            assert!(data.next(&mut at).is_some());
            for key in [Value::Num(-0.0), Value::Obj(object.clone())] {
                let key = PackedValue::pack(key);
                assert!(data.remove_word(&key));
                assert!(!data.remove_word(&key));
            }
            assert_eq!(crate::value::Gc::strong_count(&object), 1);
            assert!(matches!(data.next_owned(&mut at), Some((Value::Num(n), _)) if n.is_nan()));
            assert!(data.remove_word(&PackedValue::pack(Value::Num(f64::NAN))));
            assert_eq!(data.len(), 0);
        }
    }

    #[test]
    fn packed_keys_probe_overflow_groups_and_only_retain_insertions() {
        let object = Object::new(None);
        let packed = PackedValue::pack(Value::Obj(object.clone()));
        for kind in [CollectionKind::Set, CollectionKind::Map] {
            let mut data = CollectionData::new(kind);
            let value = PackedValue::pack(Value::Num(7.0));
            for n in 0..64 {
                let key = PackedValue::pack(Value::Num(f64::from(n * 1024)));
                assert!(data.put_words(&key, &value));
            }
            for n in 0..96 {
                let key = PackedValue::pack(Value::Num(f64::from(n * 1024)));
                let found = data.word_at(&key);
                let expected = if data.has_values() { value.bits() } else { key.bits() };
                assert_eq!(found, (n < 64).then_some(expected));
            }
            assert!(data.put_words(&packed, &value));
            assert!(data.put_words(&packed, &value));
            assert_eq!(crate::value::Gc::strong_count(&object), 3);
            assert!(data.put_words(&value, &packed));
            let copies = if data.has_values() { 4 } else { 3 };
            assert_eq!(crate::value::Gc::strong_count(&object), copies);
            assert_eq!(data.put_words(&value, &value), kind == CollectionKind::Set);
            drop(data);
            assert_eq!(crate::value::Gc::strong_count(&object), 2);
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
