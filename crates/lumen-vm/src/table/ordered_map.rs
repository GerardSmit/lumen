//! Insertion-ordered compact hash map with caller-supplied hashing and equality.
//!
//! Layout (CPython's compact dict): `entries` in insertion order, each with its hash, plus an
//! `indices` array of entry positions probed with CPython's perturb sequence. Maps of at most
//! [`LINEAR_MAX`] entries have no index and are scanned linearly. Removal leaves a tombstone so
//! entry positions stay stable; tombstones are dropped when the index is rebuilt on growth (or
//! by [`OrderedMap::compact`]), which is the only time positions move (see
//! [`OrderedMap::generation`]).
//!
//! The map never hashes or compares keys itself: the caller passes the hash and an equality
//! callback answering [`KeyEq::Equal`], [`KeyEq::NotEqual`] or [`KeyEq::Slow`] ("needs a
//! comparison that may run user code"). Slow candidates come back as [`Lookup::Slow`] so the
//! caller can run them (Python's `__eq__`) without the map borrowed, then retry.
//!
//! Positions double as iteration cursors: [`OrderedMap::next_live`] walks forward from any
//! position, and removing the entry under the cursor does not disturb it. For Lua's
//! `next(t, k)`, which resumes from a key, [`OrderedMap::remove_keep_key`] removes a value but
//! keeps its key findable by [`OrderedMap::next_after_key`] until the next compaction.

/// Entry count up to which a map has no index and lookups scan the entries.
pub const LINEAR_MAX: usize = 8;

const EMPTY: u32 = u32::MAX;
const DUMMY: u32 = u32::MAX - 1;

#[derive(Clone, Debug)]
pub struct Entry<K, V> {
    pub hash: u64,
    pub key: K,
    pub val: V,
}

/// A key comparison's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEq {
    Equal,
    NotEqual,
    /// The keys may be equal, but deciding needs a comparison the callback cannot run (one that
    /// may call user code or mutate the map).
    Slow,
}

/// The result of [`OrderedMap::lookup`].
#[derive(Debug)]
pub enum Lookup<K> {
    Found(usize),
    Missing,
    /// No candidate compared equal, but these (position, key) candidates, in probe order, need a
    /// slow comparison.
    Slow(Vec<(usize, K)>),
}

#[derive(Clone, Debug)]
enum Slot<K, V> {
    Live(Entry<K, V>),
    /// Removed by [`OrderedMap::remove_keep_key`]: the index still points here so the key can be
    /// resumed from, but lookups skip it.
    Dead { hash: u64, key: K },
    /// Removed: a tombstone holding nothing.
    Free,
}

impl<K, V> Slot<K, V> {
    #[inline]
    fn live(&self) -> Option<&Entry<K, V>> {
        match self {
            Slot::Live(e) => Some(e),
            _ => None,
        }
    }
}

/// Position `slot`'s successor in CPython's probe sequence.
#[inline]
fn probe_next(slot: usize, perturb: &mut u64, mask: usize) -> usize {
    *perturb >>= 5;
    (slot
        .wrapping_mul(5)
        .wrapping_add(*perturb as usize)
        .wrapping_add(1))
        & mask
}

/// Index size for `n` entries: the smallest power of two from 16 that is at least `3 n`.
fn index_cap(n: usize) -> usize {
    let mut cap = 16;
    while cap < n * 3 {
        cap *= 2;
    }
    cap
}

/// See the module docs.
#[derive(Clone, Debug)]
pub struct OrderedMap<K, V> {
    entries: Vec<Slot<K, V>>,
    indices: Vec<u32>,
    live: usize,
    dead: usize,
    generation: u32,
}

impl<K, V> Default for OrderedMap<K, V> {
    fn default() -> Self {
        OrderedMap {
            entries: Vec::new(),
            indices: Vec::new(),
            live: 0,
            dead: 0,
            generation: 0,
        }
    }
}

impl<K, V> OrderedMap<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    /// A map with room for `n` entries before its index needs rebuilding.
    pub fn with_capacity(n: usize) -> Self {
        let mut m = Self::default();
        m.reserve(n);
        m
    }

    /// Make room for `additional` more entries. May compact (see [`OrderedMap::generation`]).
    pub fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
        let n = self.entries.len() + additional;
        if n > LINEAR_MAX && (self.indices.is_empty() || n * 3 > self.indices.len() * 2) {
            self.rebuild(additional);
        }
    }

    /// Live entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.live
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Entry positions in use, tombstones included: every position is below this.
    #[inline]
    pub fn slots(&self) -> usize {
        self.entries.len()
    }

    /// Bumped whenever positions move (compaction) or the map is cleared: a cursor taken under
    /// another generation is stale.
    #[inline]
    pub fn generation(&self) -> u32 {
        self.generation
    }

    #[inline]
    pub fn get(&self, pos: usize) -> Option<&Entry<K, V>> {
        self.entries.get(pos).and_then(Slot::live)
    }

    /// The key at `pos`, live or kept resumable by [`OrderedMap::remove_keep_key`] (a
    /// collector reports the references dead keys still hold).
    #[inline]
    pub fn key_at(&self, pos: usize) -> Option<&K> {
        match self.entries.get(pos)? {
            Slot::Live(e) => Some(&e.key),
            Slot::Dead { key, .. } => Some(key),
            Slot::Free => None,
        }
    }

    #[inline]
    pub fn val_mut(&mut self, pos: usize) -> Option<&mut V> {
        match self.entries.get_mut(pos) {
            Some(Slot::Live(e)) => Some(&mut e.val),
            _ => None,
        }
    }

    /// The first live position at or after `pos`.
    #[inline]
    pub fn next_live(&self, mut pos: usize) -> Option<usize> {
        while pos < self.entries.len() {
            if matches!(self.entries[pos], Slot::Live(_)) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    }

    pub fn last_live(&self) -> Option<usize> {
        (0..self.entries.len())
            .rev()
            .find(|&i| matches!(self.entries[i], Slot::Live(_)))
    }

    /// Live entries in insertion order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Entry<K, V>> {
        self.entries.iter().filter_map(Slot::live)
    }

    /// Live entries with their positions.
    pub fn iter_pos(&self) -> impl DoubleEndedIterator<Item = (usize, &Entry<K, V>)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.live().map(|e| (i, e)))
    }

    /// Probe for `hash`, visiting candidate positions (live or dead) whose hash matches, in
    /// lookup order, until `visit` returns true.
    #[inline]
    fn probe(&self, hash: u64, mut visit: impl FnMut(usize, &Slot<K, V>) -> bool) {
        if self.indices.is_empty() {
            for (i, s) in self.entries.iter().enumerate() {
                if visit(i, s) {
                    return;
                }
            }
            return;
        }
        let mask = self.indices.len() - 1;
        let mut slot = (hash as usize) & mask;
        let mut perturb = hash;
        loop {
            let ix = self.indices[slot];
            if ix == EMPTY {
                return;
            }
            if ix != DUMMY && visit(ix as usize, &self.entries[ix as usize]) {
                return;
            }
            slot = probe_next(slot, &mut perturb, mask);
        }
    }

    /// The live entry for a key with hash `hash`, comparing candidates of equal hash with `eq`.
    #[inline]
    pub fn lookup(&self, hash: u64, mut eq: impl FnMut(&K) -> KeyEq) -> Lookup<K>
    where
        K: Clone,
    {
        let mut found = None;
        let mut slow: Vec<(usize, K)> = Vec::new();
        self.probe(hash, |i, s| match s {
            Slot::Live(e) if e.hash == hash => match eq(&e.key) {
                KeyEq::Equal => {
                    found = Some(i);
                    true
                }
                KeyEq::NotEqual => false,
                KeyEq::Slow => {
                    slow.push((i, e.key.clone()));
                    false
                }
            },
            _ => false,
        });
        match found {
            Some(i) => Lookup::Found(i),
            None if slow.is_empty() => Lookup::Missing,
            None => Lookup::Slow(slow),
        }
    }

    /// The live entry whose key `matches` (no slow path: for keys compared natively).
    #[inline]
    pub fn find(&self, hash: u64, mut matches: impl FnMut(&K) -> bool) -> Option<usize> {
        let mut found = None;
        self.probe(hash, |i, s| match s {
            Slot::Live(e) if e.hash == hash && matches(&e.key) => {
                found = Some(i);
                true
            }
            _ => false,
        });
        found
    }

    /// The position after which `next(t, key)` resumes: the live or dead
    /// ([`OrderedMap::remove_keep_key`]) entry whose key `matches`, then the next live position
    /// after it. `Err(())` when there is no such key.
    #[allow(clippy::result_unit_err)]
    pub fn next_after_key(
        &self,
        hash: u64,
        mut matches: impl FnMut(&K) -> bool,
    ) -> Result<Option<usize>, ()> {
        let mut found = None;
        self.probe(hash, |i, s| {
            let hit = match s {
                Slot::Live(e) => e.hash == hash && matches(&e.key),
                Slot::Dead { hash: h, key } => *h == hash && matches(key),
                Slot::Free => false,
            };
            if hit {
                found = Some(i);
            }
            hit
        });
        found.map(|i| self.next_live(i + 1)).ok_or(())
    }

    fn place(indices: &mut [u32], hash: u64, idx: u32) {
        let mask = indices.len() - 1;
        let mut slot = (hash as usize) & mask;
        let mut perturb = hash;
        while indices[slot] != EMPTY && indices[slot] != DUMMY {
            slot = probe_next(slot, &mut perturb, mask);
        }
        indices[slot] = idx;
    }

    /// Drop tombstones and rebuild the index for the live entries plus `extra` more.
    fn rebuild(&mut self, extra: usize) {
        if self.live != self.entries.len() {
            self.entries.retain(|e| matches!(e, Slot::Live(_)));
            self.dead = 0;
            self.generation = self.generation.wrapping_add(1);
        }
        let n = self.entries.len() + extra;
        if n > LINEAR_MAX {
            let mut indices = vec![EMPTY; index_cap(n)];
            for (i, e) in self.entries.iter().enumerate() {
                if let Slot::Live(e) = e {
                    Self::place(&mut indices, e.hash, i as u32);
                }
            }
            self.indices = indices;
        } else {
            self.indices = Vec::new();
        }
    }

    /// Drop every tombstone (moving positions) and resize the index to fit.
    pub fn compact(&mut self) {
        self.rebuild(0);
    }

    /// Append a key the caller knows is absent; returns its position.
    #[inline]
    pub fn insert_new(&mut self, hash: u64, key: K, val: V) -> usize {
        let n = self.entries.len() + 1;
        if n > LINEAR_MAX && (self.indices.is_empty() || n * 3 > self.indices.len() * 2) {
            self.rebuild(1);
        }
        let idx = self.entries.len();
        assert!(idx < DUMMY as usize, "ordered map exceeds u32 positions");
        self.entries.push(Slot::Live(Entry { hash, key, val }));
        if !self.indices.is_empty() {
            Self::place(&mut self.indices, hash, idx as u32);
        }
        self.live += 1;
        idx
    }

    /// Unlink index slot pointing at `pos` (for an entry with hash `hash`).
    fn unindex(&mut self, pos: usize, hash: u64) {
        if self.indices.is_empty() {
            return;
        }
        let mask = self.indices.len() - 1;
        let mut slot = (hash as usize) & mask;
        let mut perturb = hash;
        loop {
            if self.indices[slot] == pos as u32 {
                self.indices[slot] = DUMMY;
                return;
            }
            if self.indices[slot] == EMPTY {
                return;
            }
            slot = probe_next(slot, &mut perturb, mask);
        }
    }

    /// Remove the live entry at `pos`, leaving a tombstone (positions stay stable). Removing
    /// the last live entry of a map with no resumable keys resets it.
    #[inline]
    pub fn remove(&mut self, pos: usize) -> Option<Entry<K, V>> {
        let slot = self.entries.get_mut(pos)?;
        let was_dead = match slot {
            Slot::Live(_) => false,
            Slot::Dead { .. } => true,
            Slot::Free => return None,
        };
        let old = std::mem::replace(slot, Slot::Free);
        if was_dead {
            // A resumable key going for good: unlink it too.
            if let Slot::Dead { hash, .. } = old {
                self.dead -= 1;
                self.unindex(pos, hash);
            }
            return None;
        }
        let Slot::Live(e) = old else { unreachable!() };
        self.live -= 1;
        self.unindex(pos, e.hash);
        if self.live == 0 && self.dead == 0 {
            self.entries.clear();
            self.indices.clear();
            self.generation = self.generation.wrapping_add(1);
        }
        Some(e)
    }

    /// Remove the live entry at `pos` but keep its key resumable by
    /// [`OrderedMap::next_after_key`] until the next compaction (Lua: assigning `nil` to a
    /// field during traversal). Returns the value.
    pub fn remove_keep_key(&mut self, pos: usize) -> Option<V> {
        let slot = self.entries.get_mut(pos)?;
        if !matches!(slot, Slot::Live(_)) {
            return None;
        }
        let Slot::Live(e) = std::mem::replace(slot, Slot::Free) else {
            unreachable!()
        };
        *slot = Slot::Dead {
            hash: e.hash,
            key: e.key,
        };
        self.live -= 1;
        self.dead += 1;
        Some(e.val)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.indices.clear();
        self.live = 0;
        self.dead = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Empty the map and return its former contents (so they can be released later).
    pub fn take_all(&mut self) -> Self {
        let generation = self.generation.wrapping_add(1);
        let old = std::mem::take(self);
        self.generation = generation;
        old
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys compare by value; keys with `slow` set need the slow path.
    #[derive(Clone, Debug, PartialEq)]
    struct K {
        v: i64,
        slow: bool,
    }

    fn k(v: i64) -> K {
        K { v, slow: false }
    }

    fn eq(key: &K) -> impl FnMut(&K) -> KeyEq + '_ {
        move |other: &K| {
            if other.slow || key.slow {
                KeyEq::Slow
            } else if other.v == key.v {
                KeyEq::Equal
            } else {
                KeyEq::NotEqual
            }
        }
    }

    fn insert(m: &mut OrderedMap<K, i64>, hash: u64, v: i64) -> usize {
        match m.lookup(hash, eq(&k(v))) {
            Lookup::Found(pos) => {
                *m.val_mut(pos).unwrap() = v;
                pos
            }
            Lookup::Missing => m.insert_new(hash, k(v), v),
            Lookup::Slow(_) => panic!("unexpected slow path"),
        }
    }

    fn find(m: &OrderedMap<K, i64>, hash: u64, v: i64) -> Option<usize> {
        match m.lookup(hash, eq(&k(v))) {
            Lookup::Found(pos) => Some(pos),
            _ => None,
        }
    }

    fn order(m: &OrderedMap<K, i64>) -> Vec<i64> {
        m.iter().map(|e| e.key.v).collect()
    }

    #[test]
    fn insertion_order_survives_removal_and_reinsertion() {
        let mut m = OrderedMap::new();
        for i in 0..40 {
            insert(&mut m, i as u64, i);
        }
        for i in (0..40).step_by(2) {
            let pos = find(&m, i as u64, i).unwrap();
            assert_eq!(m.remove(pos).unwrap().val, i);
        }
        assert_eq!(m.len(), 20);
        assert_eq!(order(&m), (1..40).step_by(2).collect::<Vec<_>>());
        insert(&mut m, 0, 0);
        assert_eq!(*order(&m).last().unwrap(), 0);
        assert_eq!(find(&m, 0, 0), m.last_live());
        for i in (1..40).step_by(2) {
            assert!(find(&m, i as u64, i).is_some());
        }
        assert!(find(&m, 2, 2).is_none());
    }

    #[test]
    fn small_maps_scan_and_large_maps_index() {
        let mut m = OrderedMap::new();
        for i in 0..LINEAR_MAX as i64 {
            insert(&mut m, 7, i);
        }
        assert!(m.indices.is_empty());
        insert(&mut m, 7, 100);
        assert!(!m.indices.is_empty());
        for i in 0..LINEAR_MAX as i64 {
            assert_eq!(find(&m, 7, i), Some(i as usize));
        }
        assert_eq!(find(&m, 7, 100), Some(LINEAR_MAX));
    }

    #[test]
    fn tombstones_keep_positions_until_compaction() {
        let mut m = OrderedMap::new();
        for i in 0..20 {
            insert(&mut m, i as u64 * 31, i);
        }
        let generation = m.generation();
        for i in 0..10 {
            m.remove(find(&m, i as u64 * 31, i).unwrap());
        }
        assert_eq!(m.slots(), 20);
        assert_eq!(m.generation(), generation);
        assert_eq!(find(&m, 15 * 31, 15), Some(15));
        m.compact();
        assert_eq!(m.slots(), 10);
        assert_ne!(m.generation(), generation);
        assert_eq!(find(&m, 15 * 31, 15), Some(5));
        assert_eq!(order(&m), (10..20).collect::<Vec<_>>());
        // Growth compacts too.
        let mut m = OrderedMap::new();
        for i in 0..12 {
            insert(&mut m, i as u64, i);
        }
        for i in 0..11 {
            m.remove(find(&m, i as u64, i).unwrap());
        }
        for i in 100..140 {
            insert(&mut m, i as u64, i);
        }
        assert!(m.slots() < 52);
        assert_eq!(order(&m)[0], 11);
        assert_eq!(m.len(), 41);
    }

    #[test]
    fn removing_the_last_live_entry_resets_the_map() {
        let mut m = OrderedMap::new();
        let pos = insert(&mut m, 1, 1);
        m.remove(pos);
        assert_eq!(m.slots(), 0);
        assert!(m.is_empty());
    }

    #[test]
    fn cursors_survive_removing_the_current_entry() {
        let mut m = OrderedMap::new();
        for i in 0..30 {
            insert(&mut m, i as u64, i);
        }
        let mut seen = Vec::new();
        let mut pos = m.next_live(0);
        while let Some(p) = pos {
            let v = m.get(p).unwrap().key.v;
            seen.push(v);
            if v % 3 == 0 {
                m.remove(p);
            }
            pos = m.next_live(p + 1);
        }
        assert_eq!(seen, (0..30).collect::<Vec<_>>());
        assert_eq!(m.len(), 20);
    }

    #[test]
    fn next_resumes_from_a_key_even_after_its_value_went() {
        let mut m = OrderedMap::new();
        for i in 0..20 {
            insert(&mut m, i as u64, i);
        }
        let by = |v: i64| move |key: &K| key.v == v;
        // Lua `next` over the map, clearing every visited field.
        let mut seen = Vec::new();
        let mut cur = m.next_live(0);
        while let Some(p) = cur {
            let e = m.get(p).unwrap();
            let (h, v) = (e.hash, e.key.v);
            seen.push(v);
            assert_eq!(m.remove_keep_key(p), Some(v));
            cur = m.next_after_key(h, by(v)).unwrap();
        }
        assert_eq!(seen, (0..20).collect::<Vec<_>>());
        assert!(m.is_empty());
        assert!(m.next_after_key(3, by(3)).is_ok());
        assert!(m.next_after_key(99, by(99)).is_err());
        assert!(find(&m, 3, 3).is_none());
        m.compact();
        assert!(m.next_after_key(3, by(3)).is_err());
        assert_eq!(m.slots(), 0);
    }

    #[test]
    fn slow_candidates_come_back_in_probe_order() {
        let mut m = OrderedMap::new();
        for i in 0..12 {
            let key = K { v: i, slow: i % 4 == 1 };
            m.insert_new(5, key, i);
        }
        match m.lookup(5, eq(&k(9))) {
            Lookup::Slow(c) => {
                assert_eq!(c.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [1, 5, 9]);
                assert!(c.iter().all(|(p, key)| key.v == *p as i64));
            }
            other => panic!("{other:?}"),
        }
        // A fast match wins even when slow candidates were seen first.
        assert!(matches!(m.lookup(5, eq(&k(10))), Lookup::Found(10)));
        assert!(matches!(m.lookup(6, eq(&k(10))), Lookup::Missing));
    }

    #[test]
    fn many_collisions_stay_reachable() {
        let mut m = OrderedMap::new();
        for i in 0..500 {
            insert(&mut m, (i % 7) as u64, i);
        }
        for i in (0..500).step_by(3) {
            m.remove(find(&m, (i % 7) as u64, i).unwrap());
        }
        for i in 0..500 {
            assert_eq!(find(&m, (i % 7) as u64, i).is_some(), i % 3 != 0, "{i}");
        }
        assert_eq!(m.len(), 333);
        assert_eq!(
            m.find(3, |key| key.v == 10).map(|p| m.get(p).unwrap().val),
            Some(10)
        );
    }

    #[test]
    fn capacity_hints_presize_the_index() {
        let mut m: OrderedMap<K, i64> = OrderedMap::with_capacity(100);
        let cap = m.indices.len();
        assert!(cap >= 300);
        for i in 0..100 {
            insert(&mut m, i as u64, i);
        }
        assert_eq!(m.indices.len(), cap);
        let taken = m.take_all();
        assert_eq!(taken.len(), 100);
        assert!(m.is_empty() && m.slots() == 0);
    }

    #[test]
    fn probing_matches_cpython_perturbation() {
        // Index slots visited for hash 0x1234_5678_9abc with a 16-slot index.
        let (mask, mut perturb) = (15usize, 0x1234_5678_9abc_u64);
        let mut slot = (perturb as usize) & mask;
        let mut seen = vec![slot];
        for _ in 0..4 {
            slot = probe_next(slot, &mut perturb, mask);
            seen.push(slot);
        }
        // i = (5*i + perturb + 1) & mask, perturb >>= 5 first.
        let mut expect = vec![0xc];
        let (mut i, mut p) = (0xcusize, 0x1234_5678_9abc_u64);
        for _ in 0..4 {
            p >>= 5;
            i = (i * 5 + p as usize + 1) & mask;
            expect.push(i);
        }
        assert_eq!(seen, expect);
    }
}
