//! Insertion-ordered compact hash map with caller-supplied hashing and equality.
//!
//! Layout (CPython's compact dict): `entries` in insertion order, each with its hash, plus a
//! SwissTable-style index (control bytes probed eight at a time, filled to 7/8) holding entry
//! positions. Maps of at most [`LINEAR_MAX`] entries have no index and are scanned linearly.
//! Removal leaves a tombstone so entry positions stay stable; tombstones are dropped when the
//! index is rebuilt on growth (or by [`OrderedMap::compact`]), which is the only time positions
//! move (see [`OrderedMap::generation`]).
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

use alloc::{boxed::Box, vec, vec::Vec};
use core::cell::Cell;
use core::mem::MaybeUninit;

/// Byte offsets of the address and of the length in a `Vec`, which are the same for all of them.
pub fn vec_layout() -> (usize, usize) {
    let mut v: Vec<u64> = Vec::with_capacity(7);
    v.extend([1, 2, 3]);
    let p = v.as_ptr() as usize;
    // SAFETY: a `Vec` is three words.
    let words: [usize; 3] = unsafe { core::mem::transmute_copy(&v) };
    let at = |x: usize| words.iter().position(|&w| w == x).expect("vec layout") * core::mem::size_of::<usize>();
    (at(p), at(3))
}

/// Entry count up to which a map has no index and lookups scan the entries.
pub const LINEAR_MAX: usize = 8;

/// The top two bits of a slot's stored hash hold its state, so a slot is no larger than its
/// entry. Hashes are masked to the remaining bits on the way in (stored hashes are masked too).
const STATE_SHIFT: u32 = 62;
const HASH_MASK: u64 = (1 << STATE_SHIFT) - 1;
const LIVE: u64 = 0;
const DEAD: u64 = 1 << STATE_SHIFT;
const FREE: u64 = 2 << STATE_SHIFT;

/// A live entry. `hash` is the caller's hash masked to its low 62 bits.
#[derive(Clone, Debug)]
#[repr(C)]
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

/// Where [`OrderedMap::find_or_vacant`] found room for a missing key.
#[derive(Clone, Copy, Debug)]
pub struct Vacant {
    bucket: usize,
    epoch: u32,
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

/// One position: live (key and value set), dead (removed by [`OrderedMap::remove_keep_key`]:
/// key set, still indexed so it can be resumed from) or free (a tombstone holding nothing).
/// Same layout as [`Entry`], so a live slot is handed out as one.
#[repr(C)]
struct Slot<K, V> {
    meta: u64,
    key: MaybeUninit<K>,
    val: MaybeUninit<V>,
}

impl<K, V> Slot<K, V> {
    #[inline]
    fn new_live(hash: u64, key: K, val: V) -> Self {
        Slot {
            meta: hash,
            key: MaybeUninit::new(key),
            val: MaybeUninit::new(val),
        }
    }
    #[inline]
    fn state(&self) -> u64 {
        self.meta & !HASH_MASK
    }
    #[inline]
    fn hash(&self) -> u64 {
        self.meta & HASH_MASK
    }
    #[inline]
    fn is_live(&self) -> bool {
        self.state() == LIVE
    }
    #[inline]
    fn live(&self) -> Option<&Entry<K, V>> {
        if self.is_live() {
            // SAFETY: same `repr(C)` layout, and a live slot has both fields initialised.
            Some(unsafe { &*(self as *const Self as *const Entry<K, V>) })
        } else {
            None
        }
    }
    #[inline]
    fn live_mut(&mut self) -> Option<&mut Entry<K, V>> {
        if self.is_live() {
            // SAFETY: as `live`.
            Some(unsafe { &mut *(self as *mut Self as *mut Entry<K, V>) })
        } else {
            None
        }
    }
    /// The key of a live or dead slot.
    #[inline]
    fn key(&self) -> Option<&K> {
        if self.state() == FREE {
            None
        } else {
            // SAFETY: live and dead slots hold a key.
            Some(unsafe { self.key.assume_init_ref() })
        }
    }
    /// Take a live slot's entry, leaving it free.
    #[inline]
    fn take_live(&mut self) -> Entry<K, V> {
        debug_assert!(self.is_live());
        let hash = self.hash();
        self.meta = FREE;
        // SAFETY: the slot was live; marking it free first means neither field is dropped again.
        unsafe {
            Entry {
                hash,
                key: self.key.assume_init_read(),
                val: self.val.assume_init_read(),
            }
        }
    }
    /// Turn a live slot dead, returning its value.
    #[inline]
    fn kill_keep_key(&mut self) -> V {
        debug_assert!(self.is_live());
        self.meta = self.hash() | DEAD;
        // SAFETY: the slot was live; as dead it no longer owns the value.
        unsafe { self.val.assume_init_read() }
    }
    /// Drop a dead slot's key, leaving it free.
    #[inline]
    fn free_dead(&mut self) {
        debug_assert!(self.state() == DEAD);
        self.meta = FREE;
        // SAFETY: the slot was dead (key set); it is free now, so the key is dropped once.
        unsafe { self.key.assume_init_drop() };
    }
}

const _: () = assert!(core::mem::size_of::<Slot<u64, u64>>() == 24);
const _: () = assert!(core::mem::size_of::<Slot<u64, ()>>() == 16);

impl<K, V> Drop for Slot<K, V> {
    fn drop(&mut self) {
        // SAFETY: the state says which fields are initialised.
        unsafe {
            match self.state() {
                LIVE => {
                    self.key.assume_init_drop();
                    self.val.assume_init_drop();
                }
                DEAD => self.key.assume_init_drop(),
                _ => {}
            }
        }
    }
}

impl<K: Clone, V: Clone> Clone for Slot<K, V> {
    fn clone(&self) -> Self {
        // SAFETY: the state says which fields are initialised.
        unsafe {
            match self.state() {
                LIVE => Slot::new_live(
                    self.meta,
                    self.key.assume_init_ref().clone(),
                    self.val.assume_init_ref().clone(),
                ),
                DEAD => Slot {
                    meta: self.meta,
                    key: MaybeUninit::new(self.key.assume_init_ref().clone()),
                    val: MaybeUninit::uninit(),
                },
                _ => Slot {
                    meta: FREE,
                    key: MaybeUninit::uninit(),
                    val: MaybeUninit::uninit(),
                },
            }
        }
    }
}

impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Slot<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match (self.live(), self.key()) {
            (Some(e), _) => e.fmt(f),
            (None, Some(k)) => f
                .debug_struct("Dead")
                .field("hash", &self.hash())
                .field("key", k)
                .finish(),
            _ => f.write_str("Free"),
        }
    }
}

const CTRL_EMPTY: u8 = 0xff;
const CTRL_DELETED: u8 = 0x80;
const GROUP: usize = 8;
const LSB: u64 = 0x0101_0101_0101_0101;
const MSB: u64 = 0x8080_8080_8080_8080;
const MIN_BUCKETS: usize = 16;

/// A full bucket's control byte: 7 hash bits not used to pick the bucket.
#[inline]
fn tag_of(hash: u64) -> u8 {
    ((hash >> 55) & 0x7f) as u8
}

/// The bytes of `group` equal to `byte`, as their high bits. May report a false match next to
/// a true one, which the caller's hash comparison rejects.
#[inline]
fn matching(group: u64, byte: u8) -> u64 {
    let cmp = group ^ (LSB * byte as u64);
    cmp.wrapping_sub(LSB) & !cmp & MSB
}

#[inline]
fn empties(group: u64) -> u64 {
    group & (group << 1) & MSB
}

/// Entries an index of `buckets` serves: 7/8 of it, so a probe always meets an empty bucket.
#[inline]
fn capacity(buckets: usize) -> usize {
    buckets - buckets / 8
}

fn buckets_for(n: usize) -> usize {
    let mut buckets = MIN_BUCKETS;
    while capacity(buckets) < n {
        buckets *= 2;
    }
    buckets
}

/// Eight buckets: their control bytes, and the positions of the entries they are for next to those, so that
/// a hit mostly takes one cache line. Native code reads them, see [`Places`].
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct Group {
    pos: [u32; GROUP],
    ctrl: [u8; GROUP],
}

impl Group {
    const EMPTY: Group = Group { ctrl: [CTRL_EMPTY; GROUP], pos: [0; GROUP] };
}

/// Open-addressed index from hash to entry position, probed eight control bytes at a time like
/// hashbrown's SwissTable (SWAR, as its generic fallback): a miss usually costs one load of
/// control bytes and a hit touches a single position and entry.
#[derive(Clone, Debug, Default)]
struct Index {
    groups: Box<[Group]>,
}

impl Index {
    /// An index of `buckets` (a power of two, at least `GROUP`) buckets.
    fn new(buckets: usize) -> Self {
        Index { groups: vec![Group::EMPTY; buckets / GROUP].into_boxed_slice() }
    }

    /// As [`Index::new`], reporting an exhausted allocator.
    fn try_new(buckets: usize) -> Option<Self> {
        let mut groups = Vec::new();
        groups.try_reserve_exact(buckets / GROUP).ok()?;
        groups.resize(buckets / GROUP, Group::EMPTY);
        Some(Index { groups: groups.into_boxed_slice() })
    }

    #[inline]
    fn buckets(&self) -> usize {
        self.groups.len() * GROUP
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The group that probes for `hash` start at.
    #[inline(always)]
    fn first(&self, hash: u64) -> usize {
        hash as usize / GROUP & (self.groups.len() - 1)
    }

    /// The control bytes of group `at`.
    #[inline(always)]
    fn group(&self, at: usize) -> u64 {
        debug_assert!(at < self.groups.len());
        // SAFETY: probes stay below the number of groups, a power of two.
        u64::from_le_bytes(unsafe { self.groups.get_unchecked(at) }.ctrl)
    }

    /// The position that bucket `k` of group `at` is for.
    #[inline(always)]
    fn pos(&self, at: usize, k: usize) -> usize {
        // SAFETY: as in `group`.
        unsafe { self.groups.get_unchecked(at) }.pos[k % GROUP] as usize
    }

    /// Whether there is a bucket `bucket`, and it is for no position.
    #[inline]
    fn is_free(&self, bucket: usize) -> bool {
        self.groups.get(bucket / GROUP).is_some_and(|g| g.ctrl[bucket % GROUP] & CTRL_DELETED != 0)
    }

    #[inline(always)]
    fn ctrl_mut(&mut self, bucket: usize) -> &mut u8 {
        &mut self.groups[bucket / GROUP].ctrl[bucket % GROUP]
    }

    /// Try every matching control byte in one group, including tag collisions.
    #[inline(always)]
    fn in_group(&self, at: usize, mut candidates: u64, mut visit: impl FnMut(usize) -> bool) -> Option<(usize, usize)> {
        while candidates != 0 {
            let k = candidates.trailing_zeros() as usize / 8;
            let pos = self.pos(at, k);
            if visit(pos) {
                return Some((at * GROUP + k, pos));
            }
            candidates &= candidates - 1;
        }
        None
    }

    /// Visit the positions of buckets tagged like `hash`, in probe order, until `visit`
    /// returns true; returns that bucket and its position. Triangular probing over the
    /// groups visits every one once.
    #[inline]
    fn find(&self, hash: u64, mut visit: impl FnMut(usize) -> bool) -> Option<(usize, usize)> {
        let tag = tag_of(hash);
        let mut at = self.first(hash);
        let mut stride = 0;
        loop {
            let group = self.group(at);
            if let Some(hit) = self.in_group(at, matching(group, tag), &mut visit) {
                return Some(hit);
            }
            if empties(group) != 0 {
                return None;
            }
            stride += 1;
            at = (at + stride) & (self.groups.len() - 1);
        }
    }

    /// Only the first group. A rejected candidate can require a fuller equality test,
    /// so only a group with no candidates and an empty bucket proves absence.
    #[inline(always)]
    fn find_near(&self, hash: u64, visit: impl FnMut(usize) -> bool) -> Option<Option<usize>> {
        let at = self.first(hash);
        let group = self.group(at);
        let candidates = matching(group, tag_of(hash));
        if candidates == 0 {
            return (empties(group) != 0).then_some(None);
        }
        self.in_group(at, candidates, visit).map(|(_, pos)| Some(pos))
    }

    /// As [`Index::find`], but on a miss returns the bucket [`Index::insert`] would fill.
    #[inline]
    fn find_or_free(
        &self,
        hash: u64,
        mut visit: impl FnMut(usize) -> bool,
    ) -> Result<usize, usize> {
        let tag = tag_of(hash);
        let mut at = self.first(hash);
        let mut stride = 0;
        let mut free = None;
        loop {
            let group = self.group(at);
            if let Some((_, pos)) = self.in_group(at, matching(group, tag), &mut visit) {
                return Ok(pos);
            }
            let open = group & MSB;
            if free.is_none() && open != 0 {
                free = Some(at * GROUP + open.trailing_zeros() as usize / 8);
            }
            if empties(group) != 0 {
                // An empty bucket is open, so `free` is set by now.
                return Err(free.unwrap_or(at * GROUP));
            }
            stride += 1;
            at = (at + stride) & (self.groups.len() - 1);
        }
    }

    #[inline]
    fn fill(&mut self, bucket: usize, hash: u64, pos: u32) {
        let group = &mut self.groups[bucket / GROUP];
        group.ctrl[bucket % GROUP] = tag_of(hash);
        group.pos[bucket % GROUP] = pos;
    }

    /// Record `pos` under `hash`. The caller keeps at least one bucket empty.
    #[inline]
    fn insert(&mut self, hash: u64, pos: u32) {
        let mut at = self.first(hash);
        let mut stride = 0;
        loop {
            let free = self.group(at) & MSB;
            if free != 0 {
                self.fill(at * GROUP + free.trailing_zeros() as usize / 8, hash, pos);
                return;
            }
            stride += 1;
            at = (at + stride) & (self.groups.len() - 1);
        }
    }

    #[inline]
    fn erase(&mut self, bucket: usize) {
        // A probe stops at the first group with an empty bucket, so none continues past this
        // group if it already has one, and the bucket can become empty rather than deleted.
        let ends = empties(self.group(bucket / GROUP)) != 0;
        *self.ctrl_mut(bucket) = if ends { CTRL_EMPTY } else { CTRL_DELETED };
    }
}

#[derive(Clone, Debug)]
struct Hint {
    cursor: Cell<u64>,
    position: Cell<usize>,
}

impl Default for Hint {
    fn default() -> Self {
        Hint { cursor: Cell::new(u64::MAX), position: Cell::new(0) }
    }
}

impl Hint {
    #[inline]
    fn set(&self, (cursor, position): (u64, usize)) {
        self.cursor.set(cursor);
        self.position.set(position);
    }

    #[inline]
    fn get(&self) -> (u64, usize) {
        (self.cursor.get(), self.position.get())
    }
}

/// What native code needs to look up a key that is a word, at the start of a map: where the index and the entries are.
/// A probe for a hash `h` begins with the group `h / 8 & mask`, and goes on in the 1st after it, the 2nd after that and
/// so on. A group has eight positions, of 32 bits, and then as many control bytes: the bits 55 to 61 of the hash of
/// the entry at the position, or 0x80 and more without one. One that is 0xff ends the probe. A position can also be
/// that of an entry that is gone, see [`OrderedMap::STATE_BITS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Places {
    /// The address of the first group, or zero when the map has no index.
    pub groups: usize,
    /// One less than how many groups there are, which is a power of two.
    pub mask: usize,
    /// The address of the first entry, or zero without memory for any.
    pub entries: usize,
}

impl Places {
    pub const GROUP_BYTES: usize = core::mem::size_of::<Group>();
    pub const CONTROL: usize = core::mem::offset_of!(Group, ctrl);
}

/// See the module docs.
#[derive(Debug)]
#[repr(C)]
pub struct OrderedMap<K, V> {
    places: Places,
    entries: Vec<Slot<K, V>>,
    index: Index,
    live: usize,
    dead: usize,
    generation: u32,
    /// Bumped whenever the index is replaced, so a [`Vacant`] from an older index is ignored.
    epoch: u32,
    seq_base: u64,
    next_seq: u64,
    /// Empty while the entry at position `p` has sequence number `seq_base + p`, else each
    /// position's offset from `seq_base`.
    seqs: Vec<u32>,
    /// The last logical cursor [`OrderedMap::next_from_cursor`] returned and the position to
    /// resume from, so stepping over sparse sequence numbers needs no search.
    hint: Hint,
    /// Whether a removed slot is handed to the next insertion (most recently freed first), so positions never move.
    reuse: bool,
    freed: Vec<u32>,
}

impl<K: Clone, V: Clone> Clone for OrderedMap<K, V> {
    fn clone(&self) -> Self {
        let mut map = OrderedMap {
            places: Places::default(),
            entries: self.entries.clone(),
            index: self.index.clone(),
            live: self.live,
            dead: self.dead,
            generation: self.generation,
            epoch: self.epoch,
            seq_base: self.seq_base,
            next_seq: self.next_seq,
            seqs: self.seqs.clone(),
            hint: self.hint.clone(),
            reuse: self.reuse,
            freed: self.freed.clone(),
        };
        map.note_places();
        map
    }
}

impl<K, V> Default for OrderedMap<K, V> {
    fn default() -> Self {
        OrderedMap {
            places: Places::default(),
            entries: Vec::new(),
            index: Index::default(),
            live: 0,
            dead: 0,
            generation: 0,
            epoch: 0,
            seq_base: 0,
            next_seq: 0,
            seqs: Vec::new(),
            hint: Hint::default(),
            reuse: false,
            freed: Vec::new(),
        }
    }
}

impl<K, V> OrderedMap<K, V> {
    /// Byte offset of the entry vector (a `Vec` of slots laid out as [`Entry`], whose `hash`
    /// word has its top two bits clear for a live entry), for native code that reads entries.
    pub const ENTRIES_OFFSET: usize = core::mem::offset_of!(OrderedMap<K, V>, entries);
    /// Byte offsets of the sequence number of the first position, and of a `Vec` that is empty while
    /// the ones after it count up from that, for native code that steps a logical cursor.
    pub const CURSOR_OFFSETS: (usize, usize) = (core::mem::offset_of!(OrderedMap<K, V>, seq_base), core::mem::offset_of!(OrderedMap<K, V>, seqs));
    /// Byte offsets of the last cursor returned while that `Vec` was not empty, and of the position
    /// (`usize`) it is at, for the same.
    pub const HINT_OFFSETS: (usize, usize) = {
        let hint = core::mem::offset_of!(OrderedMap<K, V>, hint);
        (hint + core::mem::offset_of!(Hint, cursor), hint + core::mem::offset_of!(Hint, position))
    };
    /// Byte offsets of the address and the length of [`OrderedMap::CURSOR_OFFSETS`]' `Vec` and of the address and the
    /// length of the entries, for native code that has the layout of a `Vec` from [`vec_layout`].
    pub fn walk_offsets() -> [usize; 4] {
        let (data, len) = vec_layout();
        [Self::CURSOR_OFFSETS.1 + data, Self::CURSOR_OFFSETS.1 + len, Self::ENTRIES_OFFSET + data, Self::ENTRIES_OFFSET + len]
    }
    /// The `hash` bits that are zero for a live entry.
    pub const STATE_BITS: u64 = !HASH_MASK;
    /// Byte offset of how many live entries there are.
    pub const LIVE_OFFSET: usize = core::mem::offset_of!(OrderedMap<K, V>, live);
    /// Byte offset of the [`Places`].
    pub const PLACES_OFFSET: usize = core::mem::offset_of!(OrderedMap<K, V>, places);

    /// Where the index and the entries are now.
    #[inline]
    fn places(&self) -> Places {
        let entries = if self.entries.capacity() == 0 { 0 } else { self.entries.as_ptr() as usize };
        match self.index.groups.len() {
            0 => Places { entries, ..Places::default() },
            n => Places { groups: self.index.groups.as_ptr() as usize, mask: n - 1, entries },
        }
    }

    /// Whatever can move or drop the memory of the index or the entries ends with this.
    #[inline]
    fn note_places(&mut self) { self.places = self.places(); }

    /// Whether an entry's stored hash ([`Entry::hash`], masked) is the one a caller computed as `hash`.
    #[inline]
    pub fn same_hash(stored: u64, hash: u64) -> bool {
        stored & HASH_MASK == hash & HASH_MASK
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// The same entries in a map of their own. None when memory runs out, or when there are places of removed entries
    /// among them, which a copy should not have.
    pub fn try_copy(&self) -> Option<Self>
    where
        K: Clone,
        V: Clone,
    {
        if self.entries.len() != self.live { return None; }
        let (mut entries, mut groups) = (Vec::new(), Vec::new());
        entries.try_reserve_exact(self.entries.len()).ok()?;
        groups.try_reserve_exact(self.index.groups.len()).ok()?;
        entries.extend_from_slice(&self.entries);
        groups.extend_from_slice(&self.index.groups);
        let mut map = OrderedMap {
            live: self.live, next_seq: self.live as u64, reuse: self.reuse, entries,
            index: Index { groups: groups.into_boxed_slice() }, ..OrderedMap::default()
        };
        map.note_places();
        Some(map)
    }

    /// Hand removed slots to later insertions, most recently removed first, instead of appending. Set before filling.
    pub fn set_reuse(&mut self, on: bool) {
        self.reuse = on;
    }

    /// Reserve a bounded linear map in one fallible allocation. Appending up to
    /// n slots (including tombstones) needs neither a side index nor a resize.
    pub fn try_linear(n: usize) -> Option<Self> {
        if n > LINEAR_MAX {
            return None;
        }
        let mut map = Self::new();
        map.entries.try_reserve_exact(n).ok()?;
        map.note_places();
        Some(map)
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
        self.note_places();
        let n = self.entries.len() + additional;
        if n > LINEAR_MAX && (self.index.is_empty() || n > capacity(self.index.buckets())) {
            self.rebuild(self.live + additional, 0);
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
        self.entries.get(pos)?.key()
    }

    /// The key of a live entry, to replace with one that hashes and compares the same.
    #[inline]
    pub fn key_mut(&mut self, pos: usize) -> Option<&mut K> {
        self.entries
            .get_mut(pos)
            .and_then(Slot::live_mut)
            .map(|e| &mut e.key)
    }

    #[inline]
    pub fn val_mut(&mut self, pos: usize) -> Option<&mut V> {
        self.entries
            .get_mut(pos)
            .and_then(Slot::live_mut)
            .map(|e| &mut e.val)
    }

    /// The first live position at or after `pos`.
    #[inline]
    pub fn next_live(&self, mut pos: usize) -> Option<usize> {
        while pos < self.entries.len() {
            if self.entries[pos].is_live() {
                return Some(pos);
            }
            pos += 1;
        }
        None
    }

    pub fn last_live(&self) -> Option<usize> {
        (0..self.entries.len())
            .rev()
            .find(|&i| self.entries[i].is_live())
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

    /// Probe for `hash`, visiting candidate positions (live or dead) whose tag matches, in
    /// lookup order, until `visit` returns true.
    #[inline]
    fn probe(&self, hash: u64, mut visit: impl FnMut(usize, &Slot<K, V>) -> bool) {
        if self.index.is_empty() {
            for (i, s) in self.entries.iter().enumerate() {
                if visit(i, s) {
                    return;
                }
            }
            return;
        }
        // SAFETY: the index only holds positions below `entries.len()`.
        self.index.find(hash, |ix| {
            visit(ix, unsafe { self.entries.get_unchecked(ix) })
        });
    }

    /// The live entry for a key with hash `hash`, comparing candidates of equal hash with `eq`.
    #[inline]
    pub fn lookup(&self, hash: u64, mut eq: impl FnMut(&K) -> KeyEq) -> Lookup<K>
    where
        K: Clone,
    {
        let hash = hash & HASH_MASK;
        let mut found = None;
        let mut slow: Vec<(usize, K)> = Vec::new();
        self.probe(hash, |i, s| match s.live() {
            Some(e) if e.hash == hash => match eq(&e.key) {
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
        debug_assert!(self.places == self.places());
        let hash = hash & HASH_MASK;
        // SAFETY: `meta == hash` (state bits zero) means the slot is live.
        let mut hit =
            |s: &Slot<K, V>| s.meta == hash && matches(unsafe { s.key.assume_init_ref() });
        if self.index.is_empty() {
            return self.entries.iter().position(hit);
        }
        self.index
            // SAFETY: the index only holds positions below `entries.len()`.
            .find(hash, |ix| hit(unsafe { self.entries.get_unchecked(ix) }))
            .map(|(_, pos)| pos)
    }

    /// The live entry whose key `matches`, as [`OrderedMap::find`].
    #[inline]
    pub fn find_entry(&self, hash: u64, matches: impl FnMut(&K) -> bool) -> Option<&Entry<K, V>> {
        self.find_entry_at(hash, matches).map(|(_, entry)| entry)
    }

    /// Also return the position for a later checked update.
    #[inline]
    pub(crate) fn find_entry_at(&self, hash: u64, matches: impl FnMut(&K) -> bool) -> Option<(usize, &Entry<K, V>)> {
        let pos = self.find(hash, matches)?;
        // SAFETY: `find` returns positions of live entries.
        Some((pos, unsafe { self.entries.get_unchecked(pos).live().unwrap_unchecked() }))
    }

    /// Whether entries are found by their hash, not by a look at each.
    #[inline(always)]
    pub fn is_indexed(&self) -> bool {
        !self.index.is_empty()
    }

    /// [`OrderedMap::find_entry`] within one index group, or the linear entries of an
    /// unindexed map without asking for a hash. Returns `None` if that is inconclusive.
    #[inline(always)]
    pub fn find_near(&self, hash: impl FnOnce() -> Option<u64>, mut matches: impl FnMut(&K) -> bool) -> Option<Option<&Entry<K, V>>> {
        if self.index.is_empty() {
            return Some(self.entries.iter().filter_map(Slot::live).find(|e| matches(&e.key)));
        }
        let hash = hash()? & HASH_MASK;
        // SAFETY: the index only holds positions below `entries.len()`.
        let at = |pos| unsafe { self.entries.get_unchecked(pos) };
        let found = self.index.find_near(hash, |pos| at(pos).live().is_some_and(|e| e.hash == hash && matches(&e.key)))?;
        Some(found.and_then(|pos| at(pos).live()))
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
        let hash = hash & HASH_MASK;
        let mut found = None;
        self.probe(hash, |i, s| {
            let hit = s.hash() == hash && s.key().is_some_and(&mut matches);
            if hit {
                found = Some(i);
            }
            hit
        });
        found.map(|i| self.next_live(i + 1)).ok_or(())
    }

    /// Drop tombstones and rebuild the index for `need` entries, with at least `min_buckets`
    /// buckets (no index if `need` fits a linear scan).
    fn rebuild(&mut self, need: usize, min_buckets: usize) {
        let _ = self.rebuild_with(need, min_buckets, false);
    }

    /// As [`OrderedMap::rebuild`]. A `fallible` rebuild allocates everything before changing
    /// the map and returns false, leaving it untouched, when the allocator refuses.
    fn rebuild_with(&mut self, need: usize, min_buckets: usize, fallible: bool) -> bool {
        let wanted = need.max(self.live);
        let mut kept = Vec::new();
        let mut prepared = None;
        if fallible {
            if self.live != self.entries.len() && kept.try_reserve_exact(self.live).is_err() {
                return false;
            }
            if wanted > LINEAR_MAX {
                match Index::try_new(buckets_for(wanted).max(min_buckets)) {
                    Some(index) => prepared = Some(index),
                    None => return false,
                }
            }
        } else if self.live != self.entries.len() {
            kept.reserve_exact(self.live);
        }
        if self.live != self.entries.len() && !self.reuse {
            for (pos, e) in self.entries.iter().enumerate() {
                if e.is_live() {
                    kept.push(self.seq_offset(pos));
                }
            }
            self.entries.retain(Slot::is_live);
            self.dead = 0;
            self.generation = self.generation.wrapping_add(1);
            self.seqs = Vec::new();
            match (kept.first(), kept.last()) {
                (Some(&first), Some(&last)) => {
                    self.seq_base += first as u64;
                    let consecutive = (last - first) as usize == kept.len() - 1
                        && self.seq_base + kept.len() as u64 == self.next_seq;
                    if !consecutive {
                        kept.iter_mut().for_each(|seq| *seq -= first);
                        self.seqs = kept;
                    }
                }
                _ => self.seq_base = self.next_seq,
            }
            self.hint.set((u64::MAX, 0));
        }
        // Free the old index first so it never coexists with the new one.
        self.index = Index::default();
        self.epoch = self.epoch.wrapping_add(1);
        if need.max(self.entries.len()) > LINEAR_MAX {
            let mut index = prepared.unwrap_or_else(|| {
                Index::new(buckets_for(need.max(self.entries.len())).max(min_buckets))
            });
            for (i, e) in self.entries.iter().enumerate() {
                if e.state() == FREE {
                    continue;
                }
                index.insert(e.hash(), i as u32);
            }
            self.index = index;
        }
        self.note_places();
        true
    }

    /// Make room for `additional` more insertions so that they allocate nothing. Returns false,
    /// with the map still valid, when the allocator refuses. May compact (see
    /// [`OrderedMap::generation`]).
    #[inline]
    pub fn try_reserve(&mut self, additional: usize) -> bool {
        let n = self.entries.len().saturating_add(additional);
        let indexed = n <= LINEAR_MAX || !self.index.is_empty() && n <= capacity(self.index.buckets());
        indexed && n <= self.entries.capacity() && self.seqs.is_empty() || self.try_reserve_more(additional)
    }

    #[inline(never)]
    fn try_reserve_more(&mut self, additional: usize) -> bool {
        if self.entries.try_reserve(additional).is_err() {
            return false;
        }
        self.note_places();
        let n = self.entries.len() + additional;
        if n > LINEAR_MAX && (self.index.is_empty() || n > capacity(self.index.buckets()))
            && !self.rebuild_with(self.live + additional, 0, true)
        {
            return false;
        }
        self.seqs.is_empty() || self.seqs.try_reserve(additional).is_ok()
    }

    /// Drop every tombstone (moving positions) and resize the index to fit.
    pub fn compact(&mut self) {
        self.rebuild(self.live, 0);
    }

    /// Make room for one more entry: double the index once it is half full, else compact.
    #[cold]
    fn grow(&mut self) {
        let buckets = self.index.buckets();
        let min = if self.live >= capacity(buckets) / 2 {
            buckets * 2
        } else {
            buckets.min(buckets_for(2 * self.live + 2))
        };
        self.rebuild(self.live + 1, min);
    }

    /// Append a key the caller knows is absent; returns its position.
    #[inline]
    pub fn insert_new(&mut self, hash: u64, key: K, val: V) -> usize {
        self.insert_at(None, hash, key, val)
    }

    /// As [`OrderedMap::find`], but a miss returns where the key would go, so inserting it with
    /// [`OrderedMap::insert_vacant`] needs no second probe.
    #[inline]
    pub fn find_or_vacant(
        &self,
        hash: u64,
        mut matches: impl FnMut(&K) -> bool,
    ) -> Result<usize, Vacant> {
        let hash = hash & HASH_MASK;
        if self.index.is_empty() {
            return self.find(hash, matches).ok_or(Vacant {
                bucket: usize::MAX,
                epoch: self.epoch,
            });
        }
        let entries = &self.entries;
        self.index
            .find_or_free(hash, |ix| {
                // SAFETY: as `find`.
                let s = unsafe { entries.get_unchecked(ix) };
                s.meta == hash && matches(unsafe { s.key.assume_init_ref() })
            })
            .map_err(|bucket| Vacant {
                bucket,
                epoch: self.epoch,
            })
    }

    /// Append a key [`OrderedMap::find_or_vacant`] just reported missing (with the same hash);
    /// returns its position. A `vacant` from before another mutation still works, at the cost of
    /// a probe.
    #[inline]
    pub fn insert_vacant(&mut self, vacant: Vacant, hash: u64, key: K, val: V) -> usize {
        self.insert_at(Some(vacant), hash, key, val)
    }

    /// The position of an entry that is gone and that another key can have.
    #[inline(never)]
    fn free_place(&mut self) -> Option<usize> {
        while let Some(pos) = self.freed.pop() {
            if self.entries[pos as usize].state() == FREE {
                return Some(pos as usize);
            }
        }
        None
    }

    #[inline]
    fn insert_at(&mut self, vacant: Option<Vacant>, hash: u64, key: K, val: V) -> usize {
        let hash = hash & HASH_MASK;
        if self.reuse {
            if let Some(pos) = self.free_place() {
                self.entries[pos] = Slot::new_live(hash, key, val);
                if !self.index.is_empty() {
                    self.index.insert(hash, pos as u32);
                }
                self.live += 1;
                return pos;
            }
        }
        let n = self.entries.len() + 1;
        if n > LINEAR_MAX && (self.index.is_empty() || n > capacity(self.index.buckets())) {
            self.grow();
        }
        if !self.seqs.is_empty() {
            if self.next_seq - self.seq_base > u32::MAX as u64 {
                self.rebase();
            }
            if !self.seqs.is_empty() {
                self.seqs.push((self.next_seq - self.seq_base) as u32);
            }
        }
        self.next_seq += 1;
        let idx = self.entries.len();
        assert!(idx < u32::MAX as usize, "ordered map exceeds u32 positions");
        self.entries.push(Slot::new_live(hash, key, val));
        self.places.entries = self.entries.as_ptr() as usize;
        if !self.index.is_empty() {
            match vacant {
                Some(v)
                    if v.epoch == self.epoch
                        && self.index.is_free(v.bucket) =>
                {
                    self.index.fill(v.bucket, hash, idx as u32)
                }
                _ => self.index.insert(hash, idx as u32),
            }
        }
        self.live += 1;
        idx
    }

    /// Unlink the index bucket pointing at `pos` (for an entry with hash `hash`).
    fn unindex(&mut self, pos: usize, hash: u64) {
        if self.index.is_empty() {
            return;
        }
        if let Some((bucket, _)) = self.index.find(hash, |ix| ix == pos) {
            self.index.erase(bucket);
        }
    }

    /// Remove the live entry at `pos`, leaving a tombstone (positions stay stable). Removing
    /// the last live entry of a map with no resumable keys resets it.
    #[inline]
    pub fn remove(&mut self, pos: usize) -> Option<Entry<K, V>> {
        let slot = self.entries.get_mut(pos)?;
        match slot.state() {
            LIVE => {}
            DEAD => {
                // A resumable key going for good: unlink it too.
                let hash = slot.hash();
                slot.free_dead();
                self.dead -= 1;
                self.unindex(pos, hash);
                return None;
            }
            _ => return None,
        }
        let hash = slot.hash();
        self.unindex(pos, hash);
        Some(self.take_unindexed(pos))
    }

    /// Remove the live entry whose key `matches` (as [`OrderedMap::find`]) with a single probe.
    #[inline]
    pub fn find_remove(
        &mut self,
        hash: u64,
        mut matches: impl FnMut(&K) -> bool,
    ) -> Option<Entry<K, V>> {
        let hash = hash & HASH_MASK;
        if self.index.is_empty() {
            let pos = self.find(hash, matches)?;
            return Some(self.take_unindexed(pos));
        }
        let entries = &self.entries;
        let (bucket, pos) = self.index.find(hash, |ix| {
            // SAFETY: the index only holds positions below `entries.len()`; `meta == hash`
            // means the slot is live.
            let s = unsafe { entries.get_unchecked(ix) };
            s.meta == hash && matches(unsafe { s.key.assume_init_ref() })
        })?;
        self.index.erase(bucket);
        Some(self.take_unindexed(pos))
    }

    /// Take the live entry at `pos`, already unlinked from the index.
    #[inline]
    fn take_unindexed(&mut self, pos: usize) -> Entry<K, V> {
        let e = self.entries[pos].take_live();
        self.live -= 1;
        if self.reuse {
            self.freed.push(pos as u32);
        } else if self.live == 0 && self.dead == 0 {
            self.entries.clear();
            self.index = Index::default();
            self.note_places();
            self.generation = self.generation.wrapping_add(1);
            self.reset_seqs();
        }
        e
    }

    /// Remove the live entry at `pos` but keep its key resumable by
    /// [`OrderedMap::next_after_key`] until the next compaction (Lua: assigning `nil` to a
    /// field during traversal). Returns the value.
    pub fn remove_keep_key(&mut self, pos: usize) -> Option<V> {
        let slot = self.entries.get_mut(pos)?;
        if !slot.is_live() {
            return None;
        }
        let v = slot.kill_keep_key();
        self.live -= 1;
        self.dead += 1;
        Some(v)
    }

    #[inline]
    fn seq_offset(&self, pos: usize) -> u32 {
        if self.seqs.is_empty() {
            pos as u32
        } else {
            self.seqs[pos]
        }
    }

    fn reset_seqs(&mut self) {
        self.seq_base = self.next_seq;
        self.seqs = Vec::new();
        self.hint.set((u64::MAX, 0));
    }

    /// Keep sequence offsets within `u32`. Compaction moves `seq_base` up to the oldest entry.
    #[cold]
    fn rebase(&mut self) {
        let buckets = self.index.buckets();
        self.rebuild(self.live + 1, buckets);
        if !self.seqs.is_empty() && self.next_seq - self.seq_base > u32::MAX as u64 {
            // An entry outlived 2^32 later insertions. Renumber densely: a cursor parked inside
            // the map may then revisit or skip entries, but nothing else changes.
            self.seq_base = self.next_seq - self.entries.len() as u64;
            self.seqs = Vec::new();
            self.hint.set((u64::MAX, 0));
        }
    }

    /// The first position whose entry was inserted at or after sequence number `cursor`.
    #[inline]
    fn position_of_cursor(&self, cursor: u64) -> usize {
        let len = self.entries.len();
        if cursor <= self.seq_base {
            return 0;
        }
        let target = cursor - self.seq_base;
        if self.seqs.is_empty() {
            return target.min(len as u64) as usize;
        }
        let (hint, pos) = self.hint.get();
        if hint == cursor {
            return pos;
        }
        // Offsets rise by at least one per position, so the answer is at most `target`.
        let end = target.min(len as u64) as usize;
        self.seqs[..end].partition_point(|&seq| (seq as u64) < target)
    }

    /// The cursor of [`OrderedMap::next_from_cursor`] that continues after the entry at `pos`.
    #[inline]
    pub fn cursor_after(&self, pos: usize) -> u64 {
        if self.seqs.is_empty() { self.seq_base + pos as u64 + 1 } else { self.seq_base + self.seqs[pos] as u64 + 1 }
    }

    /// The number that a cursor tells the next entry by which is inserted: one less than the cursor that
    /// [`OrderedMap::next_from_cursor`] goes on with after it.
    pub fn next_number(&self) -> u64 {
        self.next_seq
    }

    /// Have the next entry that is inserted get `number`, which is none before the next one, so that cursors
    /// of the map that this is a copy of are good for this one too.
    pub fn skip_to(&mut self, number: u64) {
        if number <= self.next_seq {
            return;
        }
        if self.entries.is_empty() {
            self.seq_base = number;
        } else if self.seqs.is_empty() {
            self.seqs = (0..self.entries.len() as u32).collect();
        }
        self.next_seq = number;
    }

    /// Logical iteration that survives every mutation, including compaction and
    /// [`OrderedMap::clear`]: a cursor is a count of insertions (an iteration starts at 0).
    /// Returns the next live entry at or after `cursor` with its position and advances the
    /// cursor past it; at the end it moves the cursor past every insertion so far, so entries
    /// added later are still visited by a cursor that was parked there.
    #[inline]
    pub fn next_from_cursor(&self, cursor: &mut u64) -> Option<(usize, &Entry<K, V>)> {
        let start = self.position_of_cursor(*cursor);
        let Some(found) = self.entries[start..].iter().position(Slot::is_live) else {
            *cursor = (*cursor).max(self.next_seq);
            return None;
        };
        let pos = start + found;
        let entry = self.entries[pos].live()?;
        *cursor = if self.seqs.is_empty() {
            self.seq_base + pos as u64 + 1
        } else {
            let next = self.seq_base + self.seqs[pos] as u64 + 1;
            self.hint.set((next, pos + 1));
            next
        };
        Some((pos, entry))
    }

    /// Compact (moving positions, see [`OrderedMap::generation`]) and shrink the storage once
    /// removals have left it mostly empty. Cheap to call after every removal.
    #[inline]
    pub fn shrink_if_sparse(&mut self) {
        if self.reuse {
            return;
        }
        let buckets = self.index.buckets();
        if buckets > MIN_BUCKETS && self.live < capacity(buckets) / 4 {
            self.shrink();
        }
    }

    #[cold]
    fn shrink(&mut self) {
        self.rebuild(self.live, self.index.buckets() / 2);
        self.entries
            .shrink_to(capacity(self.index.buckets()).max(LINEAR_MAX));
        self.note_places();
        self.seqs.shrink_to_fit();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.freed.clear();
        self.index = Index::default();
        self.note_places();
        self.live = 0;
        self.dead = 0;
        self.generation = self.generation.wrapping_add(1);
        self.reset_seqs();
    }

    /// Empty the map and return its former contents (so they can be released later).
    pub fn take_all(&mut self) -> Self {
        let generation = self.generation.wrapping_add(1);
        let next_seq = self.next_seq;
        let old = core::mem::take(self);
        self.reuse = old.reuse;
        self.generation = generation;
        self.epoch = old.epoch.wrapping_add(1);
        self.seq_base = next_seq;
        self.next_seq = next_seq;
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
    fn the_places_are_known_after_every_change() {
        let mut m = OrderedMap::<K, i64>::try_linear(LINEAR_MAX).unwrap();
        let known = |m: &OrderedMap<K, i64>| assert_eq!((m.places, m.places.groups == 0), (m.places(), !m.is_indexed()));
        known(&m);
        for v in 0..200 {
            insert(&mut m, v as u64 * 0x9e37_79b9, v);
            known(&m);
        }
        known(&m.clone());
        for v in 0..190 {
            let at = find(&m, v as u64 * 0x9e37_79b9, v).unwrap(); m.remove(at).unwrap();
            m.shrink_if_sparse();
            known(&m);
        }
        m.compact();
        known(&m);
        m.reserve(500);
        known(&m);
        assert!(m.try_reserve(2000));
        known(&m);
        let old = m.take_all();
        known(&m);
        known(&old);
        let mut m = old;
        for v in 190..200 { let at = find(&m, v as u64 * 0x9e37_79b9, v).unwrap(); m.remove(at).unwrap(); }
        known(&m);
        insert(&mut m, 1, 1);
        m.clear();
        known(&m);
    }

    #[test]
    fn near_probes_check_tag_collisions_but_stop_after_one_group() {
        let mut m = OrderedMap::new();
        m.reserve(64);
        for i in 0..=GROUP {
            insert(&mut m, 0, i as i64);
            // A rejected candidate is inconclusive even with an empty bucket.
            assert!(m.find_near(|| Some(0), |_| false).is_none());
        }
        for i in 0..GROUP {
            let entry = m.find_near(|| Some(0), |key| key.v == i as i64);
            assert_eq!(entry.flatten().map(|e| e.val), Some(i as i64));
        }
        assert!(m.find_near(|| Some(0), |key| key.v == GROUP as i64).is_none());
        assert!(find(&m, 0, GROUP as i64).is_some());
    }

    #[test]
    fn a_copy_has_the_entries_and_none_of_the_later_changes() {
        for n in [0, 1, LINEAR_MAX as i64, LINEAR_MAX as i64 + 1, 100] {
            let mut m = OrderedMap::new();
            for v in 0..n { insert(&mut m, v as u64 % 7, v); }
            let mut copy = m.try_copy().unwrap();
            assert_eq!((copy.len(), order(&copy), copy.is_indexed()), (m.len(), order(&m), m.is_indexed()));
            assert_eq!((copy.places, copy.next_seq), (copy.places(), n as u64));
            for v in 0..n { assert_eq!(find(&copy, v as u64 % 7, v), Some(v as usize)); }
            for v in n..n + 40 { insert(&mut copy, v as u64 % 7, v); }
            assert_eq!((m.len() as i64, copy.len() as i64), (n, n + 40));
            for v in 0..n + 40 { assert_eq!((find(&m, v as u64 % 7, v).is_some(), find(&copy, v as u64 % 7, v).is_some()), (v < n, true)); }
            // A cursor goes over the copy as over any map.
            let mut cursor = 0;
            let mut seen = Vec::new();
            while let Some((_, e)) = copy.next_from_cursor(&mut cursor) { seen.push(e.key.v); }
            assert_eq!(seen, (0..n + 40).collect::<Vec<_>>());
            if n == 0 { continue; }
            let at = find(&copy, 0, 0).unwrap();
            copy.remove(at).unwrap();
            assert!(copy.try_copy().is_none());
            assert_eq!(m.try_copy().unwrap().len(), m.len());
        }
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
        assert!(m.index.is_empty());
        insert(&mut m, 7, 100);
        assert!(!m.index.is_empty());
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
            let key = K {
                v: i,
                slow: i % 4 == 1,
            };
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
        let cap = m.index.buckets();
        assert!(capacity(cap) >= 100);
        for i in 0..100 {
            insert(&mut m, i as u64, i);
        }
        assert_eq!(m.index.buckets(), cap);
        let taken = m.take_all();
        assert_eq!(taken.len(), 100);
        assert!(m.is_empty() && m.slots() == 0);
    }

    #[test]
    fn vacant_slots_insert_without_a_second_probe_and_survive_mutation() {
        let mut m: OrderedMap<K, i64> = OrderedMap::new();
        for i in 0..200 {
            let h = (i % 13) as u64 * 0x0123_4567_89ab_cdef;
            let vacant = m.find_or_vacant(h, |key| key.v == i).unwrap_err();
            m.insert_vacant(vacant, h, k(i), i);
            assert_eq!(m.find_or_vacant(h, |key| key.v == i).ok(), Some(i as usize));
        }
        // A vacant taken before other inserts, removals and a regrowth is still placed right.
        let h = 77;
        let stale = m.find_or_vacant(h, |key| key.v == 1000).unwrap_err();
        for i in 0..150 {
            let h = (i % 13) as u64 * 0x0123_4567_89ab_cdef;
            m.find_remove(h, |key| key.v == i).unwrap();
        }
        for i in 500..700 {
            insert(&mut m, i as u64, i);
        }
        m.insert_vacant(stale, h, k(1000), 1000);
        assert!(find(&m, h, 1000).is_some());
        for i in (150..200).chain(500..700) {
            let h = if i < 200 {
                (i % 13) as u64 * 0x0123_4567_89ab_cdef
            } else {
                i as u64
            };
            assert!(find(&m, h, i).is_some(), "{i}");
        }
        assert_eq!(m.len(), 251);
    }
    #[test]
    fn colliding_tags_and_deleted_buckets_keep_probes_correct() {
        let mut index = Index::new(2 * GROUP);
        // All share one hash, so they fill the first group and spill into the next.
        let hash = 0x7fu64 << 55;
        let n = GROUP + 4;
        for pos in 0..n {
            index.insert(hash, pos as u32);
        }
        for pos in 0..n {
            let (bucket, found) = index.find(hash, |p| p == pos).unwrap();
            assert_eq!((index.pos(bucket / GROUP, bucket % GROUP), found), (pos, pos));
        }
        let (bucket, _) = index.find(hash, |p| p == 3).unwrap();
        index.erase(bucket);
        assert_eq!(*index.ctrl_mut(bucket), CTRL_DELETED);
        assert!(index.find(hash, |p| p == 3).is_none());
        assert!(index.find(hash, |p| p == n - 1).is_some());
        assert!(index.find(1 << 55, |_| true).is_none());
        // Every candidate of a matching tag is visited, in probe order.
        let mut seen = Vec::new();
        index.find(hash, |p| {
            seen.push(p);
            false
        });
        assert_eq!(seen, (0..n).filter(|&p| p != 3).collect::<Vec<_>>());
        // A miss reports the deleted bucket as the place to insert.
        assert_eq!(index.find_or_free(hash, |_| false), Err(bucket));
    }

    fn drain(m: &OrderedMap<K, i64>, cursor: &mut u64) -> Vec<i64> {
        core::iter::from_fn(|| m.next_from_cursor(cursor).map(|(_, e)| e.val)).collect()
    }

    #[test]
    fn cursors_survive_compaction_and_sequence_rebase() {
        let mut m = OrderedMap::new();
        for n in 0..64 {
            insert(&mut m, n as u64, n);
        }
        let mut cursor = 0;
        for _ in 0..10 {
            m.next_from_cursor(&mut cursor);
        }
        for n in 0..60 {
            if n != 10 && n != 40 {
                let pos = find(&m, n as u64, n).unwrap();
                m.remove(pos);
            }
        }
        m.compact();
        assert!(m.slots() < 64);
        assert!(!m.seqs.is_empty());
        assert_eq!(drain(&m, &mut cursor), [10, 40, 60, 61, 62, 63]);

        let mut cursor = 0;
        m.next_from_cursor(&mut cursor);
        m.next_seq = m.seq_base + u32::MAX as u64 + 1;
        let pos = find(&m, 10, 10).unwrap();
        m.remove(pos);
        insert(&mut m, 99, 99);
        assert_eq!(m.seq_base, 40);
        assert_eq!(drain(&m, &mut cursor), [40, 60, 61, 62, 63, 99]);
    }

    #[test]
    fn a_copy_with_the_same_numbers_takes_the_same_cursors() {
        let mut m = OrderedMap::new();
        for n in 0..40 {
            insert(&mut m, n as u64, n);
        }
        for n in (0..40).filter(|n| n % 7 != 3) {
            let pos = find(&m, n as u64, n).unwrap();
            m.remove(pos);
        }
        let (mut copy, mut cursor) = (OrderedMap::new(), 0);
        while let Some((_, e)) = m.next_from_cursor(&mut cursor) {
            copy.skip_to(cursor - 1);
            insert(&mut copy, e.hash, e.val);
        }
        copy.skip_to(m.next_number());
        for m in [&mut m, &mut copy] {
            insert(m, 99, 99);
        }
        for cursor in 0..=41 {
            let (mut one, mut other) = (cursor, cursor);
            assert_eq!(drain(&m, &mut one), drain(&copy, &mut other), "from {cursor}");
            assert_eq!(one, other);
        }
    }

    #[test]
    fn cursors_survive_clear_and_see_later_entries() {
        let mut m = OrderedMap::new();
        insert(&mut m, 1, 1);
        let mut cursor = 0;
        assert!(m.next_from_cursor(&mut cursor).is_some());
        m.clear();
        insert(&mut m, 2, 2);
        assert_eq!(drain(&m, &mut cursor), [2]);
        assert_eq!(drain(&m, &mut 0), [2]);
        let mut parked = 0;
        assert_eq!(drain(&m, &mut parked), [2]);
        drop(m.take_all());
        insert(&mut m, 3, 3);
        assert_eq!(drain(&m, &mut parked), [3]);
    }

    #[test]
    fn deleting_the_oldest_entries_keeps_sequence_numbers_implicit() {
        let mut m = OrderedMap::new();
        let mut cursor = 0;
        for n in 0..10_000 {
            insert(&mut m, n as u64, n);
            if n >= 100 {
                let pos = find(&m, (n - 100) as u64, n - 100).unwrap();
                m.remove(pos);
            }
            if n == 5_000 {
                assert_eq!(drain(&m, &mut cursor).len(), 100);
            }
        }
        assert!(m.seqs.is_empty());
        assert!(m.slots() <= 400);
        assert_eq!(drain(&m, &mut cursor), (9_900..10_000).collect::<Vec<_>>());
    }

    #[test]
    fn shrink_if_sparse_releases_the_index_and_keeps_cursors() {
        let mut m = OrderedMap::new();
        for n in 0..1000 {
            insert(&mut m, n as u64, n);
        }
        let mut cursor = 0;
        m.next_from_cursor(&mut cursor);
        for n in 0..990 {
            let pos = find(&m, n as u64, n).unwrap();
            m.remove(pos);
            m.shrink_if_sparse();
        }
        assert_eq!(m.len(), 10);
        assert!(m.index.buckets() <= 64);
        assert!(find(&m, 995, 995).is_some());
        assert!(find(&m, 5, 5).is_none());
        assert_eq!(drain(&m, &mut cursor), (990..1000).collect::<Vec<_>>());
    }
}
