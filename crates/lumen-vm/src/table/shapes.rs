//! Object shapes (hidden classes): the ordered key list every object of a shape shares, and the
//! transition tree that makes structurally-identical objects converge on one shape. Generic over
//! the key type through [`ShapeKeys`]; JS property maps use `Shape<JsKeys>` (keys are interned
//! `Rc<str>`, `length` / `prototype` are the memoized special keys).
use lumen_common::fasthash::{FastMap, FastSet};
use lumen_common::memcat::{CategoryTag, Guard, enter_if_generic};
use std::borrow::Borrow;
use std::cell::{Cell, OnceCell};
use std::hash::Hash;
use std::rc::Rc;

/// What a [`ShapeTable`] needs to know about its keys.
pub trait ShapeKeys: Sized + 'static {
    /// The stored, interned key (JS: `Rc<str>`).
    type Key: Clone + Eq + Hash + Borrow<Self::Ref>;
    /// The borrowed form lookups take (JS: `str`). Must hash as `Key` does.
    type Ref: ?Sized + Eq + Hash;
    /// Per-table data kept alongside the interned keys (JS: each key's string value), told
    /// about keys the table drops through [`ShapeKeys::evict`].
    type Side: Default;
    /// What objects of one shape may have in common besides their keys, held weakly (JS: the
    /// prototype). See [`ShapeTable::root_of`].
    type Base: 'static;

    /// Which of the two special keys `key` is (`Some(0)` / `Some(1)`), whose slots every shape
    /// memoizes so their lookups need no scan or hash. JS: `length` and `prototype`.
    fn special(key: &Self::Ref) -> Option<usize>;
    /// Whether the properties under `key` are hidden: nothing lists or copies them ([`Shape::hides`]).
    fn hidden(_key: &Self::Ref) -> bool {
        false
    }
    /// The hash a shape's [`SlotIndex`] buckets `key` by.
    fn hash(key: &Self::Ref) -> u64;
    /// Whether stored key `k` is `key` (pointer equality first for interned keys).
    fn key_eq(k: &Self::Key, key: &Self::Ref) -> bool;
    /// A new stored key for `key`'s content.
    fn make(key: &Self::Ref) -> Self::Key;
    /// The placeholder key of the empty root shape (never read).
    fn placeholder() -> Self::Key;
    /// The key that stands in an owned shape where one was taken out ([`Shape::take_key`]): it is
    /// [`ShapeKeys::hidden`], and nothing asks for it. `None`: those behind it move up instead.
    fn gap() -> Option<Self::Key> {
        None
    }
    /// Whether `key` is [`ShapeKeys::gap`].
    fn is_gap(_key: &Self::Ref) -> bool {
        false
    }
    /// Whether anything besides the intern table holds `k` (the table drops it otherwise).
    fn referenced_elsewhere(k: &Self::Key) -> bool;
    /// `k` is leaving the intern table.
    fn evict(_side: &mut Self::Side, _k: &Self::Key) {}
    /// Whether what `base` stands for is no more, and with it every object that had it.
    fn gone(base: &Self::Base) -> bool;
}

/// The id of the shape without keys that tells nothing of a base. Maps without a shape pointer have the
/// id of a shape without keys, this one or that of their base ([`ShapeTable::root_of`]), so adding the
/// same first key to two of them lands on the same child shape.
pub const SHAPE_EMPTY: u32 = 0;

/// The [`Shape::base`] of shapes that tell nothing of it.
pub const NO_BASE: usize = 0;

/// The bits no shape id has, for what an object adds to the copy of the id it keeps.
pub const SHAPE_MARKS: u32 = 0b1111 << 27;

/// Key count up to which a shape answers lookups by a linear scan of its key list; past it a hash
/// index.
pub const INDEX_THRESHOLD: usize = 8;

/// Named-key count past which an object leaves the shared transition tree for an *owned* shape
/// (see [`Shape`]). Bounds the depth of a shared chain (and so the cost of walking one) and stops
/// dictionary-style objects (`o[k] = v` in a loop) from minting one shared shape per insert.
pub const OWNED_THRESHOLD: usize = 128;

/// Slots from which on taking a key out of an owned shape leaves a gap.
const GAPS_FROM: usize = 32;

/// Chain-walk lookups a shared shape past [`INDEX_THRESHOLD`] keys answers before it builds its
/// key list and hash index.
const PROBES_BEFORE_INDEX: u8 = 3;
const _: () = assert!(std::mem::align_of::<SlotIndex>() > PROBES_BEFORE_INDEX as usize);

/// `Shape::special` "no such key".
pub const NO_SLOT: u32 = u32::MAX;

#[inline(always)]
fn shapes_mem() -> Guard {
    enter_if_generic(CategoryTag::SHAPES)
}

/// An object shape: the ordered sequence of *named* keys, shared by every object that added the
/// same keys in the same order. Slot `i` of any object of this shape holds the value of key `i`.
/// Attributes are NOT encoded; an inline cache re-checks them at the slot.
///
/// Two kinds share this type (see [`Keys`]):
/// - **Shared** shapes live in the [`ShapeTable`] transition tree, are immutable, and are held
///   by the table until nothing else references them (see [`ShapeTable::sweep`]); `id` keys
///   the table's id index and is never reused. Each stores only its own last key and a pointer
///   to its parent: a chain of `n` keys costs `n` keys, not `n(n+1)/2`. The full ordered list is
///   materialised once, on demand, for the shapes that are iterated — most shapes in a chain are
///   intermediates an object passes through during construction and never asks for its key
///   order.
/// - **Owned** shapes belong to exactly one object (strong count 1, never in the table): an
///   object that grew past [`OWNED_THRESHOLD`] keys, or whose removals keep leading to key lists
///   nothing had before ([`MAX_CHURN`]), detaches to one. Its key list mutates in place, and every structural mutation gives it a fresh `id` so
///   a stale inline cache (shape id, slot) can never match a different key list.
pub struct Shape<P: ShapeKeys> {
    pub id: u32,
    /// Named-key count: the chain depth of a shared shape, the list length of an owned one.
    len: u32,
    /// Slots of the two special keys (see [`ShapeKeys::special`]), or [`NO_SLOT`]: answered
    /// without a scan or hash. JS reads `special[0]` (`length`) from compiled code.
    pub special: [u32; 2],
    /// One of the keys is hidden ([`ShapeKeys::hidden`]).
    pub hides: bool,
    /// Where that is which all objects of the shape have as their base, or [`NO_BASE`].
    base: usize,
    keys: Keys<P>,
    /// Shapes made for the removals on the way here (see [`ShapeTable::without`]).
    churn: Cell<u32>,
    /// What the language notes of the values under the last key, of all objects of this shape and of those
    /// that come from it by adding keys.
    pub seen: Cell<u16>,
    /// Built lazily on a lookup once `len > INDEX_THRESHOLD`; an owned shape keeps it current on
    /// append and drops it on any other structural change.
    index: IndexCell,
}

/// A shape's optional [`SlotIndex`] in one word, so the probe counter [`Shape::find`] keeps
/// before indexing costs no extra field: values up to [`PROBES_BEFORE_INDEX`] count chain-walk
/// lookups, anything larger is the address of the boxed index.
struct IndexCell(Cell<usize>);

impl IndexCell {
    const fn new() -> Self {
        IndexCell(Cell::new(0))
    }

    #[inline(always)]
    fn get(&self) -> Option<&SlotIndex> {
        let word = self.0.get();
        // SAFETY: a word past the probe range is a live `Box<SlotIndex>` owned by this cell,
        // replaced only through `&mut self` or while no index is set.
        (word > PROBES_BEFORE_INDEX as usize).then(|| unsafe { &*(word as *const SlotIndex) })
    }

    fn get_mut(&mut self) -> Option<&mut SlotIndex> {
        let word = self.0.get();
        // SAFETY: as in `get`, and `&mut self` makes the borrow unique.
        (word > PROBES_BEFORE_INDEX as usize).then(|| unsafe { &mut *(word as *mut SlotIndex) })
    }

    fn get_or_init(&self, make: impl FnOnce() -> Box<SlotIndex>) -> &SlotIndex {
        if self.get().is_none() {
            self.0.set(Box::into_raw(make()) as usize);
        }
        self.get().expect("just set")
    }

    /// Count one chain-walk lookup; false once the budget is spent.
    fn take_probe(&self) -> bool {
        let word = self.0.get();
        let spare = word < PROBES_BEFORE_INDEX as usize;
        if spare {
            self.0.set(word + 1);
        }
        spare
    }
}

impl Drop for IndexCell {
    fn drop(&mut self) {
        let word = self.0.get();
        if word > PROBES_BEFORE_INDEX as usize {
            // SAFETY: see `get`; the cell is going away, so nothing borrows the index.
            drop(unsafe { Box::from_raw(word as *mut SlotIndex) });
        }
    }
}

/// A shape's key → slot hash index: open addressing with linear probing. Keys are not
/// duplicated — a tag match is confirmed against the shape's key list. Buckets are 32-bit (8-bit
/// hash tag, 24-bit slot) while every slot fits, so a typical shape pays 4 bytes per bucket; an
/// object with 16M+ keys falls back to 64-bit buckets (32-bit tag, 32-bit slot). Growth rebuilds
/// from the key list, since a narrow bucket cannot be rehashed on its own.
pub struct SlotIndex {
    buckets: Buckets,
    len: u32,
}

enum Buckets {
    Narrow(Box<[u32]>),
    Wide(Box<[u64]>),
}

const EMPTY_BUCKET: u64 = u64::MAX;
const EMPTY_NARROW: u32 = u32::MAX;
/// Key count up to which every slot fits a narrow bucket's 24 bits (and no bucket equals
/// [`EMPTY_NARROW`]).
const NARROW_LIMIT: usize = 0x00ff_ffff;
const NARROW_SLOT_MASK: u32 = 0x00ff_ffff;

impl SlotIndex {
    fn new<P: ShapeKeys>(keys: &[P::Key]) -> SlotIndex {
        let cap = (keys.len() * 4 / 3 + 1).next_power_of_two().max(16);
        let buckets = if keys.len() <= NARROW_LIMIT {
            Buckets::Narrow(vec![EMPTY_NARROW; cap].into_boxed_slice())
        } else {
            Buckets::Wide(vec![EMPTY_BUCKET; cap].into_boxed_slice())
        };
        let mut index = SlotIndex { buckets, len: 0 };
        for (slot, k) in keys.iter().enumerate().filter(|(_, k)| !P::is_gap((*k).borrow())) {
            index.place::<P>(k.borrow(), slot as u32);
        }
        index
    }

    fn place<P: ShapeKeys>(&mut self, key: &P::Ref, slot: u32) {
        let h = P::hash(key);
        match &mut self.buckets {
            Buckets::Narrow(b) => {
                let mask = b.len() - 1;
                let mut i = (h >> 32) as usize & mask;
                while b[i] != EMPTY_NARROW {
                    i = (i + 1) & mask;
                }
                b[i] = (((h >> 56) as u32) << 24) | slot;
            }
            Buckets::Wide(b) => {
                let mask = b.len() - 1;
                let mut i = (h >> 32) as usize & mask;
                while b[i] != EMPTY_BUCKET {
                    i = (i + 1) & mask;
                }
                b[i] = (h >> 32 << 32) | slot as u64;
            }
        }
        self.len += 1;
    }

    /// Register the key just appended to `keys` at `slot`.
    fn push<P: ShapeKeys>(&mut self, keys: &[P::Key], slot: u32) {
        let cap = match &self.buckets {
            Buckets::Narrow(b) => b.len(),
            Buckets::Wide(b) => b.len(),
        };
        let full = (self.len as usize + 1) * 4 > cap * 3;
        let outgrown = matches!(self.buckets, Buckets::Narrow(_)) && keys.len() > NARROW_LIMIT;
        if full || outgrown {
            *self = SlotIndex::new::<P>(keys);
        } else {
            self.place::<P>(keys[slot as usize].borrow(), slot);
        }
    }

    #[inline]
    fn get<P: ShapeKeys>(&self, keys: &[P::Key], h: u64, is: impl Fn(&P::Key) -> bool) -> Option<u32> {
        match &self.buckets {
            Buckets::Narrow(b) => {
                let tag = (h >> 56) as u32;
                let mask = b.len() - 1;
                let mut i = (h >> 32) as usize & mask;
                loop {
                    let e = b[i];
                    if e == EMPTY_NARROW {
                        return None;
                    }
                    let slot = e & NARROW_SLOT_MASK;
                    if e >> 24 == tag && is(&keys[slot as usize]) {
                        return Some(slot);
                    }
                    i = (i + 1) & mask;
                }
            }
            Buckets::Wide(b) => {
                let tag = (h >> 32) as u32;
                let mask = b.len() - 1;
                let mut i = tag as usize & mask;
                loop {
                    let e = b[i];
                    if e == EMPTY_BUCKET {
                        return None;
                    }
                    if (e >> 32) as u32 == tag && is(&keys[e as u32 as usize]) {
                        return Some(e as u32);
                    }
                    i = (i + 1) & mask;
                }
            }
        }
    }
}

/// Where a shape's keys live.
enum Keys<P: ShapeKeys> {
    /// A shared shape: `key` is slot `len - 1`, the rest are the parent's. The empty root shape
    /// has no parent and a placeholder key that is never read (`len == 0`). `flat` is the whole
    /// ordered list, built on the first request for it.
    Chain {
        parent: Option<Rc<Shape<P>>>,
        key: P::Key,
        flat: OnceCell<Box<[P::Key]>>,
    },
    /// An owned shape's mutable key list, and how many of them are [`ShapeKeys::gap`]s.
    Owned(Vec<P::Key>, u32),
}

impl<P: ShapeKeys> Shape<P> {
    fn root(id: u32, base: usize) -> Self {
        Shape {
            id,
            len: 0,
            special: [NO_SLOT; 2],
            hides: false,
            base,
            keys: Keys::Chain {
                parent: None,
                key: P::placeholder(),
                flat: OnceCell::new(),
            },
            churn: Cell::new(0),
            seen: Cell::new(0),
            index: IndexCell::new(),
        }
    }

    fn child(parent: &Rc<Self>, id: u32, key: P::Key) -> Self {
        let slot = parent.len;
        let mut special = parent.special;
        if let Some(i) = P::special(key.borrow()) {
            special[i] = slot;
        }
        Shape {
            id,
            len: slot + 1,
            special,
            hides: parent.hides || P::hidden(key.borrow()),
            base: parent.base,
            keys: Keys::Chain {
                parent: Some(parent.clone()),
                key,
                flat: OnceCell::new(),
            },
            churn: Cell::new(parent.churn.get()),
            seen: Cell::new(0),
            index: IndexCell::new(),
        }
    }

    /// An owned shape holding `keys` under id `id`, for an object with this base.
    pub fn new_owned(id: u32, base: usize, keys: Vec<P::Key>) -> Self {
        let mut shape = Shape {
            id,
            len: keys.len() as u32,
            special: [NO_SLOT; 2],
            hides: false,
            base,
            keys: Keys::Owned(keys, 0),
            churn: Cell::new(0),
            seen: Cell::new(0),
            index: IndexCell::new(),
        };
        shape.remember_special_slots();
        shape
    }

    /// An owned copy of `self`'s key list under id `id`. A shared shape's list is copied out of
    /// its chain without being materialised on it: the copy is what gets used.
    pub fn to_owned_shape(&self, id: u32) -> Self {
        let keys = match &self.keys {
            Keys::Owned(keys, _) => keys.clone(),
            Keys::Chain { flat, .. } => match flat.get() {
                Some(flat) => flat.to_vec(),
                None => {
                    let mut keys: Vec<P::Key> = self.chain().map(|(_, k)| k.clone()).collect();
                    keys.reverse();
                    keys
                }
            },
        };
        Shape::new_owned(id, self.base, keys)
    }

    #[inline]
    pub fn owned(&self) -> bool {
        matches!(self.keys, Keys::Owned(..))
    }

    /// See [`ShapeTable::root_of`].
    #[inline]
    pub fn base(&self) -> usize {
        self.base
    }

    /// The object of an owned shape has this base now.
    pub fn set_base(&mut self, base: usize) {
        debug_assert!(self.owned());
        self.base = base;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The last key (slot `len - 1`), or `None` for an empty shape.
    pub fn last_key(&self) -> Option<&P::Key> {
        match &self.keys {
            Keys::Chain { key, .. } => (self.len > 0).then_some(key),
            Keys::Owned(keys, _) => keys.last(),
        }
    }

    /// The parent chain from `self` down to (excluding) the root; each shape's `key`.
    #[inline]
    pub fn chain(&self) -> impl Iterator<Item = (&Self, &P::Key)> {
        let mut cur = Some(self);
        std::iter::from_fn(move || {
            let s = cur?;
            match &s.keys {
                Keys::Chain { parent, key, .. } if s.len > 0 => {
                    cur = parent.as_deref();
                    Some((s, key))
                }
                _ => None,
            }
        })
    }

    /// The ordered key list. Materialised on first use for a shared shape (and kept: a shape
    /// that is iterated once tends to be iterated again).
    pub fn keys(&self) -> &[P::Key] {
        match &self.keys {
            Keys::Owned(keys, _) => keys,
            Keys::Chain { .. } if self.len == 0 => &[],
            Keys::Chain { flat, .. } => flat.get_or_init(|| {
                let _mem = shapes_mem();
                let mut keys: Vec<P::Key> = self.chain().map(|(_, k)| k.clone()).collect();
                keys.reverse();
                keys.into_boxed_slice()
            }),
        }
    }

    /// The key at `slot` (`< len`), without materialising a shared shape's list.
    pub fn key_at(&self, slot: usize) -> &P::Key {
        match &self.keys {
            Keys::Owned(keys, _) => &keys[slot],
            Keys::Chain { flat, .. } => match flat.get() {
                Some(flat) => &flat[slot],
                None => {
                    let hops = self.len as usize - 1 - slot;
                    self.chain().nth(hops).expect("slot < len").1
                }
            },
        }
    }

    /// Whether the ordered list has been materialised (census).
    pub fn flat_built(&self) -> bool {
        matches!(&self.keys, Keys::Chain { flat, .. } if flat.get().is_some())
    }

    /// Whether this shape holds a hash index (census).
    pub fn has_index(&self) -> bool {
        self.index.get().is_some()
    }

    /// A shared shape's index confirms hits against its materialised key list, so indexing one
    /// builds that list too.
    fn make_index(&self) -> Box<SlotIndex> {
        let _mem = shapes_mem();
        Box::new(SlotIndex::new::<P>(self.keys()))
    }

    /// The slot of `key`, or `None`.
    #[inline(always)]
    pub fn find(&self, key: &P::Ref) -> Option<u32> {
        // The special keys are the hottest in their language (JS: every push/pop/length read;
        // every `new`); their slots are memoized per shape.
        if let Some(i) = P::special(key) {
            let slot = self.special[i];
            return (slot != NO_SLOT).then_some(slot);
        }
        self.find_by(|| P::hash(key), |k| P::key_eq(k, key))
    }

    /// The slot of the key that `is` tells and that [`ShapeKeys::hash`] gives `hash` for. It is none of
    /// the special ones.
    #[inline(always)]
    pub fn find_by(&self, hash: impl Fn() -> u64, is: impl Fn(&P::Key) -> bool) -> Option<u32> {
        if let Some(index) = self.index.get() {
            return index.get::<P>(self.keys(), hash(), is);
        }
        if self.len as usize > INDEX_THRESHOLD {
            // A shape an object grows through (an object literal or constructor adding its
            // ninth key and on) is probed once, to find the key absent, and then never again:
            // walking its chain for the first few lookups spares it a key list and a hash index
            // that nothing would read.
            if let Keys::Chain { flat, .. } = &self.keys {
                if flat.get().is_none() && self.index.take_probe() {
                    return self
                        .chain()
                        .find(|(_, k)| is(k))
                        .map(|(s, _)| s.len - 1);
                }
            }
            return self
                .index
                .get_or_init(|| self.make_index())
                .get::<P>(self.keys(), hash(), is);
        }
        let flat: &[P::Key] = match &self.keys {
            Keys::Owned(keys, _) => keys,
            Keys::Chain { flat, .. } => match flat.get() {
                Some(flat) => flat,
                None => {
                    return self
                        .chain()
                        .find(|(_, k)| is(k))
                        .map(|(s, _)| s.len - 1);
                }
            },
        };
        flat.iter().position(is).map(|i| i as u32)
    }

    /// [`Shape::find`] for the existence check before inserting `key`. A shared shape past the
    /// scan threshold that is only being grown through (an object under construction) must not
    /// spend its index budget on that check, or every intermediate shape of a long constructor
    /// chain would end up with a key list and a hash index nothing reads. A recorded transition
    /// by `key` (`has_transition(self.id, key)`, see [`ShapeTable::has_transition`]) proves the
    /// key absent; otherwise the chain is walked.
    #[inline]
    pub fn find_for_insert(
        &self,
        key: &P::Ref,
        has_transition: impl FnOnce(u32, &P::Ref) -> bool,
    ) -> Option<u32> {
        if self.len as usize > INDEX_THRESHOLD
            && P::special(key).is_none()
            && self.index.get().is_none()
        {
            if let Keys::Chain { flat, .. } = &self.keys {
                if flat.get().is_none() {
                    if has_transition(self.id, key) {
                        return None;
                    }
                    return self
                        .chain()
                        .find(|(_, k)| P::key_eq(k, key))
                        .map(|(s, _)| s.len - 1);
                }
            }
        }
        self.find(key)
    }

    fn owned_keys_mut(&mut self) -> &mut Vec<P::Key> {
        match &mut self.keys {
            Keys::Owned(keys, _) => keys,
            Keys::Chain { .. } => unreachable!("shared shapes are immutable"),
        }
    }

    /// Append `key` (absent) as the last slot. Owned shapes only.
    pub fn push_key(&mut self, key: P::Key) {
        let slot = self.len;
        if let Some(i) = P::special(key.borrow()) {
            self.special[i] = slot;
        }
        self.hides |= P::hidden(key.borrow());
        let Keys::Owned(keys, _) = &mut self.keys else {
            unreachable!("shared shapes are immutable")
        };
        keys.push(key);
        self.len += 1;
        if let Some(index) = self.index.get_mut() {
            index.push::<P>(keys, slot);
        }
    }

    /// Put a gap in the place of the key at `slot`, so that no other one moves and the index stays
    /// right. `None`, and nothing is done, for a shared shape and for one with few keys. Otherwise
    /// whether half of the slots are gaps now: the owner has to close them ([`Shape::retain_keys`]).
    pub fn take_key(&mut self, slot: usize) -> Option<bool> {
        let Keys::Owned(keys, gaps) = &mut self.keys else { return None };
        if keys.len() < GAPS_FROM {
            return None;
        }
        // The bucket keeps the slot, and with it the way to those that were put behind it.
        let was = std::mem::replace(&mut keys[slot], P::gap()?);
        *gaps += 1;
        if let Some(i) = P::special(was.borrow()) {
            self.special[i] = NO_SLOT;
        }
        self.hides = true;
        Some(*gaps * 2 >= self.len)
    }

    /// Remove the key at `slot`, shifting later keys down. Owned shapes only.
    pub fn remove_key(&mut self, slot: usize) {
        self.owned_keys_mut().remove(slot);
        self.len -= 1;
        self.index = IndexCell::new();
        self.remember_special_slots();
    }

    /// Keep only the keys `keep(slot, key)` accepts. Owned shapes only.
    pub fn retain_keys(&mut self, mut keep: impl FnMut(usize, &P::Ref) -> bool) {
        let mut slot = 0;
        let keys = self.owned_keys_mut();
        keys.retain(|k| {
            let ok = keep(slot, k.borrow());
            slot += 1;
            ok
        });
        self.len = keys.len() as u32;
        self.index = IndexCell::new();
        self.remember_special_slots();
    }

    fn remember_special_slots(&mut self) {
        let mut special = [NO_SLOT; 2];
        for (slot, k) in self.keys().iter().enumerate() {
            if let Some(i) = P::special(k.borrow()) {
                special[i] = slot as u32;
            }
        }
        self.special = special;
        self.hides = self.keys().iter().any(|k| P::hidden(k.borrow()));
        if let Keys::Owned(keys, gaps) = &mut self.keys {
            *gaps = if self.hides { keys.iter().filter(|k| P::is_gap((*k).borrow())).count() as u32 } else { 0 };
        }
    }
}

/// A transition-table key: the parent shape and the key added. Lookups by `(id, &Ref)` go
/// through [`TransitionParts`], so a dynamic key needs no allocation to find its child.
struct TransitionKey<P: ShapeKeys> {
    parent: u32,
    key: P::Key,
}

struct TransitionLookup<'a, P: ShapeKeys>(u32, &'a P::Ref);

trait TransitionParts<P: ShapeKeys> {
    fn parts(&self) -> (u32, &P::Ref);
}

impl<P: ShapeKeys> TransitionParts<P> for TransitionKey<P> {
    fn parts(&self) -> (u32, &P::Ref) {
        (self.parent, self.key.borrow())
    }
}

impl<P: ShapeKeys> TransitionParts<P> for TransitionLookup<'_, P> {
    fn parts(&self) -> (u32, &P::Ref) {
        (self.0, self.1)
    }
}

impl<'a, P: ShapeKeys> Borrow<dyn TransitionParts<P> + 'a> for TransitionKey<P> {
    fn borrow(&self) -> &(dyn TransitionParts<P> + 'a) {
        self
    }
}

impl<P: ShapeKeys> Hash for dyn TransitionParts<P> + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<P: ShapeKeys> Hash for TransitionKey<P> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<P: ShapeKeys> PartialEq for dyn TransitionParts<P> + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl<P: ShapeKeys> Eq for dyn TransitionParts<P> + '_ {}

impl<P: ShapeKeys> PartialEq for TransitionKey<P> {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl<P: ShapeKeys> Eq for TransitionKey<P> {}

/// Interned keys: every key stored in a shape is the table's key for its content, so equal keys
/// are pointer-equal (the fast path of [`ShapeKeys::key_eq`]) and a dynamic key needs no
/// allocation once its content is known. The table holds one reference per key; an amortized
/// sweep drops the keys nothing else references, so it stays bounded by the keys that are
/// alive.
struct KeyTable<P: ShapeKeys> {
    set: FastSet<P::Key>,
    side: P::Side,
    sweep_at: usize,
}

const KEY_SWEEP_MIN: usize = 8192;

impl<P: ShapeKeys> KeyTable<P> {
    fn intern(&mut self, key: &P::Ref) -> P::Key {
        if let Some(k) = self.set.get(key) {
            return k.clone();
        }
        if self.set.len() >= self.sweep_at.max(KEY_SWEEP_MIN) {
            self.sweep();
        }
        let k = P::make(key);
        self.set.insert(k.clone());
        k
    }

    fn sweep(&mut self) {
        let side = &mut self.side;
        self.set.retain(|k| {
            let keep = P::referenced_elsewhere(k);
            if !keep {
                P::evict(side, k);
            }
            keep
        });
        self.sweep_at = (self.set.len() * 2).max(KEY_SWEEP_MIN);
    }
}

/// Transitions one shape may have before further new keys detach objects to owned shapes
/// (V8's `kMaxNumberOfTransitions`): objects keyed by unbounded data (`{[id]: v}`) would
/// otherwise mint a shared shape per distinct key.
pub const MAX_TRANSITIONS: u32 = 1536;

/// Shapes that removals from one object may make, one after another, before it detaches. Objects of
/// one kind that lose some of their properties soon meet the key lists of each other; one that is
/// used as a dictionary has a new list each time.
pub const MAX_CHURN: u32 = 1024;

/// Floor for [`ShapeTable::sweep_at`].
const SWEEP_MIN: usize = 4096;

/// An id without marks that no shape has.
pub const SHAPE_NONE: u32 = (1 << 27) - 1;
/// The last shared id: owned ids have the top bit.
const MAX_SHARED_ID: u32 = SHAPE_NONE - 1;
/// The first id of an owned shape; they count down to the top bit alone.
const FIRST_OWNED_ID: u32 = !SHAPE_MARKS - 1;

/// The shape transition trees plus the id → shape index and the key intern table. A shape id
/// encodes an *ordered sequence of keys* and the base of the object — two maps share an id exactly
/// when they added the same keys in the same order, for objects with the same base.
/// `transitions[(parent, key)] = child` is memoized, so
/// structurally-identical objects converge on one shape — which is what makes a shared per-site
/// cache's shape compare meaningful. A structural *removal* leads to the shape of the keys that are
/// left, as if the key had never been added ([`ShapeTable::without`]).
///
/// Shapes no object, child shape or compiled code references are reclaimed by an amortized
/// [`ShapeTable::sweep`]. Ids are never reused, so an inline cache still holding a reclaimed
/// shape's id can never match a live object again; a creation IC resolving its recorded child
/// by id sees `None` and takes the ordinary transition.
pub struct ShapeTable<P: ShapeKeys> {
    transitions: FastMap<TransitionKey<P>, Rc<Shape<P>>>,
    keys: KeyTable<P>,
    /// Shared shapes by id. Each holds one strong count here and one in `transitions`, or in `roots`.
    by_id: FastMap<u32, Rc<Shape<P>>>,
    /// The shapes without keys, by where the base of their objects is.
    roots: FastMap<usize, (P::Base, Rc<Shape<P>>)>,
    /// Those asked for last, by the same.
    lately: Box<[(usize, u32); ROOTS]>,
    /// The id the next shared shape gets: monotonic, so a reclaimed id is never handed out again.
    next_id: u32,
    /// Live transitions out of each shape that has any (see [`MAX_TRANSITIONS`]).
    children: FastMap<u32, u32>,
    /// The shape that removing the key at a slot of a shape led to.
    removals: FastMap<(u32, u32), u32>,
    /// The shape with the keys of one and another base.
    rebased: FastMap<(u32, usize), u32>,
    /// Those asked for last, by the id of the one.
    rebases: Box<[Option<(u32, Rc<Shape<P>>)>; ROOTS]>,
    /// Shapes whose `Rc` handle compiled code embeds (see [`ShapeTable::pin`]): never swept.
    pinned: FastSet<u32>,
    /// `by_id` size past which the next new shape triggers a sweep.
    sweep_at: usize,
    /// Owned-shape ids count down from here so they never collide with a tree id.
    next_owned: u32,
    /// The transitions taken last, by the parent and the size of the key.
    steps: Box<[Option<Step<P>>; STEPS]>,
}

/// The number of transitions [`ShapeTable::step`] can find.
const STEPS: usize = 256;

/// The number of bases that need no search.
const ROOTS: usize = 64;

fn lately_at(base: usize) -> usize {
    ((base >> 4) ^ (base >> 11)) % ROOTS
}

struct Step<P: ShapeKeys> {
    parent: u32,
    child: Rc<Shape<P>>,
}

fn step_at<K: ?Sized>(parent: u32, key: &K) -> usize {
    // Equal borrowed keys need not share an address. Size is a cheap hint for
    // slices and strings; step still checks the parent and the entire key.
    (std::mem::size_of_val(key) ^ (parent as usize).wrapping_mul(0x9E37_79B1)) % STEPS
}

/// Shared-shape table sizes for a heap census.
pub struct ShapeTableCensus {
    /// Shared shapes in the transition tree (including the empty root).
    pub shapes: usize,
    /// Keys the shapes *represent* (sum of chain depths): what a flat per-shape list would
    /// store.
    pub keys: usize,
    /// Shapes whose ordered key list has been materialised, and the keys those lists hold.
    pub flat_lists: usize,
    pub flat_keys: usize,
    /// Shapes holding a hash index.
    pub indexes: usize,
    /// Approximate bytes: shape allocations, materialised lists and transition-table entries
    /// (not the hash indexes' tables).
    pub bytes: usize,
}

impl<P: ShapeKeys> Default for ShapeTable<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: ShapeKeys> ShapeTable<P> {
    pub fn new() -> Self {
        let mut by_id = FastMap::default();
        by_id.insert(SHAPE_EMPTY, Rc::new(Shape::root(SHAPE_EMPTY, NO_BASE)));
        ShapeTable {
            transitions: Default::default(),
            keys: KeyTable {
                set: Default::default(),
                side: Default::default(),
                sweep_at: 0,
            },
            by_id,
            roots: Default::default(),
            lately: Box::new([(NO_BASE, SHAPE_EMPTY); ROOTS]),
            next_id: SHAPE_EMPTY + 1,
            children: Default::default(),
            removals: Default::default(),
            rebased: Default::default(),
            rebases: Box::new([const { None }; ROOTS]),
            pinned: Default::default(),
            sweep_at: SWEEP_MIN,
            next_owned: FIRST_OWNED_ID,
            steps: Box::new([const { None }; STEPS]),
        }
    }

    /// The child of the shape `parent` by `key`, which `parent` lacks then, when that transition was
    /// taken lately with the same text.
    #[inline]
    pub fn step(&self, parent: u32, key: &P::Ref) -> Option<&Rc<Shape<P>>> {
        let step = self.steps[step_at(parent, key)].as_ref()?;
        (step.parent == parent && step.child.last_key().is_some_and(|k| P::key_eq(k, key))).then_some(&step.child)
    }

    /// The shape without keys that tells nothing of a base.
    pub fn root(&self) -> Rc<Shape<P>> {
        self.by_id[&SHAPE_EMPTY].clone()
    }

    /// The id of the shape without keys of the objects whose base is at the address `base`, which
    /// `hold` makes a hold on. All shapes that lead on from there tell that their objects have that
    /// base: whoever knows the shape of an object need not ask for its base.
    #[inline]
    pub fn root_of(&mut self, base: usize, hold: impl FnOnce() -> P::Base) -> u32 {
        let (at, id) = self.lately[lately_at(base)];
        if at == base { id } else { self.find_root(base, hold) }
    }

    #[cold]
    fn find_root(&mut self, base: usize, hold: impl FnOnce() -> P::Base) -> u32 {
        if base == NO_BASE {
            return SHAPE_EMPTY;
        }
        let known = self.roots.get(&base).map(|r| r.1.id);
        let id = known.unwrap_or_else(|| {
            if self.by_id.len() > self.sweep_at {
                self.sweep();
            }
            let id = self.next_id;
            if id > MAX_SHARED_ID {
                return SHAPE_EMPTY;
            }
            let _mem = shapes_mem();
            self.next_id += 1;
            let root = Rc::new(Shape::root(id, base));
            self.by_id.insert(id, root.clone());
            self.roots.insert(base, (hold(), root));
            id
        });
        self.lately[lately_at(base)] = (base, id);
        id
    }

    /// What there is a hold on at the address `base`.
    pub fn base(&self, base: usize) -> Option<&P::Base> {
        self.roots.get(&base).map(|r| &r.0)
    }

    /// What was at the address `base` is gone, and all objects that had it for their base are.
    pub fn end_base(&mut self, base: usize) {
        if self.roots.get(&base).is_none_or(|r| !P::gone(&r.0)) {
            return;
        }
        self.lately[lately_at(base)] = (NO_BASE, SHAPE_EMPTY);
        if let Some((_, root)) = self.roots.remove(&base) {
            self.by_id.remove(&root.id);
            self.pinned.remove(&root.id);
        }
    }

    /// Let go of all bases, before the objects they are go.
    pub fn end_bases(&mut self) {
        self.lately.fill((NO_BASE, SHAPE_EMPTY));
        for (_, (_, root)) in self.roots.drain() {
            self.by_id.remove(&root.id);
        }
    }

    /// The shape without keys of id `root`, or where that is gone the one that tells of no base.
    fn empty(&self, root: u32) -> Rc<Shape<P>> {
        self.by_id.get(&root).filter(|s| s.is_empty()).cloned().unwrap_or_else(|| self.root())
    }

    /// The base that the shape without keys of id `root` tells of.
    pub fn base_of(&self, root: u32) -> usize {
        self.by_id.get(&root).filter(|s| s.is_empty()).map_or(NO_BASE, |s| s.base)
    }

    /// The id of the shape without keys that `shape` leads on from, or could.
    pub fn root_id(&self, shape: &Shape<P>) -> u32 {
        self.roots.get(&shape.base).map_or(SHAPE_EMPTY, |r| r.1.id)
    }

    /// The shape with the keys of the shared shape `from` for objects with the base `base`, which has a
    /// root. `None`: the caller detaches to an owned shape.
    #[inline]
    pub fn rebased(&mut self, from: &Rc<Shape<P>>, base: usize) -> Option<Rc<Shape<P>>> {
        match &self.rebases[lately_at(base) ^ from.id as usize % ROOTS] {
            Some((id, to)) if *id == from.id && to.base == base => Some(to.clone()),
            _ => self.find_rebased(from, base),
        }
    }

    #[inline(never)]
    fn find_rebased(&mut self, from: &Rc<Shape<P>>, base: usize) -> Option<Rc<Shape<P>>> {
        let to = self.rebased.get(&(from.id, base)).and_then(|to| self.by_id.get(to)).cloned();
        let to = to.or_else(|| self.rebase(from, base))?;
        self.rebases[lately_at(base) ^ from.id as usize % ROOTS] = Some((from.id, to.clone()));
        Some(to)
    }

    fn rebase(&mut self, from: &Rc<Shape<P>>, base: usize) -> Option<Rc<Shape<P>>> {
        let mut to = self.roots.get(&base).map_or_else(|| self.root(), |r| r.1.clone());
        let mut keys: Vec<P::Key> = from.chain().map(|(_, key)| key.clone()).collect();
        keys.reverse();
        for key in &keys {
            to = self.transition(&to, key.borrow(), true)?;
        }
        self.rebased.insert((from.id, base), to.id);
        Some(to)
    }

    /// A fresh id for an owned shape (one that was just created or mutated structurally).
    pub fn fresh_owned_id(&mut self) -> u32 {
        let id = self.next_owned;
        // Wrap back below the sentinel instead of colliding with the tree range for as long as
        // possible (1e9 detaches — the same ABA odds the previous fresh-id scheme accepted).
        self.next_owned = if id <= 1 << 31 { FIRST_OWNED_ID } else { id - 1 };
        id
    }

    /// The memoized child of `parent` by `key`, created if absent. `None` when `capped` and
    /// `parent` already has [`MAX_TRANSITIONS`] children, or the id space is spent: the caller
    /// detaches to an owned shape.
    pub fn transition(
        &mut self,
        parent: &Rc<Shape<P>>,
        key: &P::Ref,
        capped: bool,
    ) -> Option<Rc<Shape<P>>> {
        if let Some(c) = self
            .transitions
            .get(&TransitionLookup::<P>(parent.id, key) as &dyn TransitionParts<P>)
        {
            self.steps[step_at(parent.id, key)] = Some(Step { parent: parent.id, child: c.clone() });
            return Some(c.clone());
        }
        let _mem = shapes_mem();
        let key = self.keys.intern(key);
        if self.by_id.len() > self.sweep_at {
            self.sweep();
        }
        let n = self.children.get(&parent.id).copied().unwrap_or(0);
        if capped && (n >= MAX_TRANSITIONS || self.next_id > MAX_SHARED_ID) {
            return None;
        }
        let id = self.next_id;
        assert!(id <= MAX_SHARED_ID, "shape table exhausted");
        self.next_id += 1;
        let child = Rc::new(Shape::child(parent, id, key.clone()));
        self.by_id.insert(id, child.clone());
        self.transitions.insert(
            TransitionKey {
                parent: parent.id,
                key: key.clone(),
            },
            child.clone(),
        );
        self.children.insert(parent.id, n + 1);
        Some(child)
    }

    /// The (capped) child by `key` of `parent`, or without one of the shape without keys of id `root`.
    pub fn transition_from(
        &mut self,
        parent: Option<&Rc<Shape<P>>>,
        root: u32,
        key: &P::Ref,
    ) -> Option<Rc<Shape<P>>> {
        match parent {
            Some(p) => self.transition(p, key, true),
            None => {
                let empty = self.empty(root);
                self.transition(&empty, key, true)
            }
        }
    }

    /// The shape of the keys of the shared shape `from` without the one at `slot`: the later keys move
    /// down by one. `None`: the caller detaches to an owned shape (see [`MAX_CHURN`]).
    pub fn without(&mut self, from: &Rc<Shape<P>>, slot: usize) -> Option<Rc<Shape<P>>> {
        let removal = (from.id, slot as u32);
        if let Some(to) = self.removals.get(&removal).and_then(|to| self.by_id.get(to)) {
            return Some(to.clone());
        }
        if from.churn.get() >= MAX_CHURN {
            return None;
        }
        let mut later = Vec::with_capacity(from.len() - slot - 1);
        let mut at = from;
        while at.len() > slot {
            let Keys::Chain { parent: Some(parent), key, .. } = &at.keys else { return None };
            if at.len() > slot + 1 {
                later.push(key.clone());
            }
            at = parent;
        }
        let mut to = at.clone();
        let first = self.next_id;
        for key in later.iter().rev() {
            to = self.transition(&to, key.borrow(), true)?;
        }
        let made = self.next_id - first;
        if made != 0 {
            to.churn.set(from.churn.get() + made);
        }
        self.removals.insert(removal, to.id);
        Some(to)
    }

    /// Whether `key` already has a transition out of shape `parent` (so `parent` lacks it).
    pub fn has_transition(&self, parent: u32, key: &P::Ref) -> bool {
        self.transitions
            .contains_key(&TransitionLookup::<P>(parent, key) as &dyn TransitionParts<P>)
    }

    /// Drop every shared shape referenced only by this table (no object, child shape, cached
    /// handle or compiled code holds it), with its transition entry. Children always have larger
    /// ids than their parent, so one pass in descending id order also reclaims a parent whose
    /// last child goes earlier in the same pass. Re-arms at twice the surviving size, which
    /// keeps the cost amortized O(log n) per shape created.
    pub fn sweep(&mut self) {
        self.steps.fill_with(|| None);
        self.rebases.fill_with(|| None);
        let gone: Vec<usize> = self.roots.iter().filter(|(_, r)| P::gone(&r.0)).map(|(&base, _)| base).collect();
        gone.into_iter().for_each(|base| self.end_base(base));
        let mut ids: Vec<u32> = self.by_id.values().filter(|s| !s.is_empty()).map(|s| s.id).collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        for id in ids {
            if self.pinned.contains(&id) {
                // Code that makes objects of a base keeps that.
                let base = self.by_id.get(&id).map_or(NO_BASE, |s| s.base);
                if base == NO_BASE || self.roots.contains_key(&base) {
                    continue;
                }
                self.pinned.remove(&id);
            }
            if self.by_id.get(&id).is_none_or(|s| Rc::strong_count(s) != 2) {
                continue;
            }
            let shape = self.by_id.remove(&id).expect("present");
            self.children.remove(&id);
            if let Keys::Chain {
                parent: Some(p),
                key,
                ..
            } = &shape.keys
            {
                self.transitions.remove(
                    &TransitionLookup::<P>(p.id, key.borrow()) as &dyn TransitionParts<P>
                );
                if let std::collections::hash_map::Entry::Occupied(mut e) =
                    self.children.entry(p.id)
                {
                    *e.get_mut() -= 1;
                    if *e.get() == 0 {
                        e.remove();
                    }
                }
            }
        }
        let by_id = &self.by_id;
        self.removals.retain(|(from, _), to| by_id.contains_key(from) && by_id.contains_key(to));
        self.rebased.retain(|(from, _), to| by_id.contains_key(from) && by_id.contains_key(to));
        self.sweep_at = (self.by_id.len() * 2).max(SWEEP_MIN);
        self.keys.sweep();
    }

    /// The shared shape with id `id`, or `None` once it has been reclaimed (or for an owned id).
    pub fn by_id(&self, id: u32) -> Option<&Rc<Shape<P>>> {
        self.by_id.get(&id)
    }

    /// [`ShapeTable::by_id`], pinning the shape: compiled code embeds its handle, so the table
    /// keeps it for its own lifetime.
    pub fn pin(&mut self, id: u32) -> Option<&Rc<Shape<P>>> {
        let s = self.by_id.get(&id)?;
        self.pinned.insert(id);
        Some(s)
    }

    /// A fresh owned shape holding `keys`' key list (an object detaches from the tree), or without any the
    /// one of an object whose shape without keys is that of id `root`.
    pub fn owned_from(&mut self, keys: Option<&Shape<P>>, root: u32) -> Rc<Shape<P>> {
        let _mem = shapes_mem();
        let id = self.fresh_owned_id();
        Rc::new(match keys {
            Some(k) => k.to_owned_shape(id),
            None => Shape::new_owned(id, self.empty(root).base, Vec::new()),
        })
    }

    /// The interned key for `key`'s content.
    pub fn intern(&mut self, key: &P::Ref) -> P::Key {
        self.keys.intern(key)
    }

    /// The interned key for `key`'s content, if there is one.
    pub fn interned(&self, key: &P::Ref) -> Option<&P::Key> {
        self.keys.set.get(key)
    }

    /// Number of interned keys.
    pub fn interned_len(&self) -> usize {
        self.keys.set.len()
    }

    /// Drop the interned keys nothing else references (also part of [`ShapeTable::sweep`]).
    pub fn sweep_keys(&mut self) {
        self.keys.sweep();
    }

    pub fn side(&self) -> &P::Side {
        &self.keys.side
    }

    pub fn side_mut(&mut self) -> &mut P::Side {
        &mut self.keys.side
    }

    pub fn census(&self) -> ShapeTableCensus {
        let mut c = ShapeTableCensus {
            shapes: self.by_id.len(),
            keys: 0,
            flat_lists: 0,
            flat_keys: 0,
            indexes: 0,
            bytes: 0,
        };
        for s in self.by_id.values() {
            c.keys += s.len();
            if s.flat_built() {
                c.flat_lists += 1;
                c.flat_keys += s.len();
            }
            if s.has_index() {
                c.indexes += 1;
            }
        }
        let rc_box = std::mem::size_of::<Shape<P>>() + 2 * std::mem::size_of::<usize>();
        let transition = std::mem::size_of::<(TransitionKey<P>, Rc<Shape<P>>)>();
        c.bytes = c.shapes * rc_box
            + c.flat_keys * std::mem::size_of::<P::Key>()
            + self.transitions.len() * transition;
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Toy keys: interned `Rc<[u8]>`, with `b"len"` and `b"proto"` as the special keys and a
    /// side table counting evictions.
    struct Bytes;

    impl ShapeKeys for Bytes {
        type Key = Rc<[u8]>;
        type Ref = [u8];
        type Side = usize;
        type Base = std::rc::Weak<usize>;
        fn special(key: &[u8]) -> Option<usize> {
            match key {
                b"len" => Some(0),
                b"proto" => Some(1),
                _ => None,
            }
        }
        fn hash(key: &[u8]) -> u64 {
            lumen_common::fasthash::hash_bytes(key)
        }
        fn key_eq(k: &Rc<[u8]>, key: &[u8]) -> bool {
            **k == *key
        }
        fn make(key: &[u8]) -> Rc<[u8]> {
            Rc::from(key)
        }
        fn placeholder() -> Rc<[u8]> {
            Rc::from(&b""[..])
        }
        fn gap() -> Option<Rc<[u8]>> {
            Some(Rc::from(&b"-"[..]))
        }
        fn is_gap(key: &[u8]) -> bool {
            key == b"-"
        }
        fn referenced_elsewhere(k: &Rc<[u8]>) -> bool {
            Rc::strong_count(k) > 1
        }
        fn evict(side: &mut usize, _k: &Rc<[u8]>) {
            *side += 1;
        }
        fn gone(base: &std::rc::Weak<usize>) -> bool {
            base.strong_count() == 0
        }
    }

    type Table = ShapeTable<Bytes>;

    fn root_of(t: &mut Table, base: &Rc<usize>) -> u32 {
        t.root_of(Rc::as_ptr(base) as usize, || Rc::downgrade(base))
    }

    fn grow(t: &mut Table, keys: &[&str]) -> Rc<Shape<Bytes>> {
        let mut s = t.root();
        for k in keys {
            s = t.transition(&s, k.as_bytes(), true).unwrap();
        }
        s
    }

    #[test]
    fn recent_steps_accept_equal_slices_and_reject_same_size_collisions() {
        let mut t = Table::new();
        let root = t.root();
        let child = t.transition(&root, b"name", true).unwrap();
        t.transition(&root, b"name", true).unwrap();
        let copy = b"name".to_vec();
        assert_eq!(t.step(root.id, &copy).unwrap().id, child.id);
        assert!(t.step(root.id, b"else").is_none());
        assert!(t.step(child.id, &copy).is_none());
    }

    #[test]
    fn equal_key_sequences_converge_and_lookups_answer_slots() {
        let mut t = Table::new();
        let a = grow(&mut t, &["x", "len", "y"]);
        let b = grow(&mut t, &["x", "len", "y"]);
        assert!(Rc::ptr_eq(&a, &b));
        let c = grow(&mut t, &["len", "x", "y"]);
        assert_ne!(a.id, c.id);
        assert_eq!(a.find(b"y"), Some(2));
        assert_eq!(a.find(b"len"), Some(1));
        assert_eq!(a.special, [1, NO_SLOT]);
        assert_eq!(c.find(b"len"), Some(0));
        assert_eq!(a.find(b"z"), None);
        assert_eq!(a.key_at(0).as_ref(), b"x");
        assert!(!a.flat_built());
        let keys: Vec<&[u8]> = a.keys().iter().map(|k| &**k).collect();
        assert_eq!(keys, [&b"x"[..], b"len", b"y"]);
        assert!(a.flat_built());
        assert!(Rc::ptr_eq(a.last_key().unwrap(), &t.intern(b"y")));
    }

    #[test]
    fn long_chains_index_after_their_probe_budget() {
        let mut t = Table::new();
        let names: Vec<String> = (0..INDEX_THRESHOLD * 2).map(|i| format!("k{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let s = grow(&mut t, &refs);
        // A recorded transition proves absence without spending the probe budget.
        let child = t.transition(&s, b"next", true).unwrap();
        assert_eq!(s.find_for_insert(b"next", |id, k| t.has_transition(id, k)), None);
        assert!(!s.has_index());
        for (i, n) in names.iter().enumerate() {
            assert_eq!(s.find(n.as_bytes()), Some(i as u32));
        }
        assert!(s.has_index());
        assert_eq!(child.find(b"next"), Some(names.len() as u32));
    }

    #[test]
    fn owned_shapes_mutate_in_place_and_track_special_slots() {
        let mut t = Table::new();
        let shared = grow(&mut t, &["a", "proto", "b"]);
        let mut owned = t.owned_from(Some(&shared), SHAPE_EMPTY);
        assert!(owned.owned() && owned.id > MAX_SHARED_ID);
        let m = Rc::get_mut(&mut owned).unwrap();
        m.remove_key(0);
        assert_eq!(m.find(b"proto"), Some(0));
        let len = t.intern(b"len");
        m.push_key(len);
        assert_eq!(m.special, [2, 0]);
        m.retain_keys(|_, k| k != b"proto");
        assert_eq!(m.special, [1, NO_SLOT]);
        assert_eq!(m.len(), 2);
        for i in 0..20 {
            m.push_key(t.intern(format!("o{i}").as_bytes()));
        }
        assert_eq!(m.find(b"o19"), Some(21));
        assert!(m.has_index());
        m.push_key(t.intern(b"o20"));
        assert_eq!(m.find(b"o20"), Some(22));
    }

    #[test]
    fn a_key_taken_out_of_a_large_owned_shape_leaves_a_gap() {
        let mut t = Table::new();
        let mut owned = t.owned_from(None, SHAPE_EMPTY);
        let m = Rc::get_mut(&mut owned).unwrap();
        m.push_key(t.intern(b"len"));
        assert_eq!(m.take_key(0), None, "few keys");
        for i in 1..GAPS_FROM * 2 {
            m.push_key(t.intern(format!("o{i}").as_bytes()));
        }
        assert_eq!(m.find(b"o9"), Some(9));
        for i in 0..GAPS_FROM {
            assert_eq!(m.take_key(i), Some(i + 1 == GAPS_FROM));
            assert!(m.has_index());
            assert_eq!(m.find(format!("o{i}").as_bytes()), None);
        }
        assert_eq!(m.special, [NO_SLOT; 2]);
        // An index that is made anew has no room for the gaps.
        for i in 0..GAPS_FROM * 4 {
            m.push_key(t.intern(format!("n{i}").as_bytes()));
        }
        for i in GAPS_FROM..GAPS_FROM * 2 {
            assert_eq!(m.find(format!("o{i}").as_bytes()), Some(i as u32));
        }
        m.retain_keys(|_, k| !Bytes::is_gap(k));
        assert_eq!((m.len(), m.find(b"n0")), (GAPS_FROM * 5, Some(GAPS_FROM as u32)));
        assert_eq!(m.take_key(0), Some(false));
        let copy = m.to_owned_shape(m.id);
        assert_eq!(copy.find(b"n0"), Some(GAPS_FROM as u32));
    }

    #[test]
    fn sweep_reclaims_unreferenced_shapes_and_keys() {
        let mut t = Table::new();
        let parent = grow(&mut t, &["p"]);
        let child = t.transition(&parent, b"c", true).unwrap();
        let (pid, cid) = (parent.id, child.id);
        drop(parent);
        t.sweep();
        assert!(t.by_id(pid).is_some(), "a live child keeps its parent");
        drop(child);
        t.sweep();
        assert!(t.by_id(cid).is_none() && t.by_id(pid).is_none());
        assert_eq!(t.interned_len(), 0);
        assert_eq!(*t.side(), 2);
        let again = grow(&mut t, &["p"]);
        assert!(again.id > cid, "a reclaimed id is not handed out again");
        let id = again.id;
        assert!(t.pin(id).is_some());
        drop(again);
        t.sweep();
        assert!(t.by_id(id).is_some());
    }

    #[test]
    fn shapes_tell_the_base_of_their_objects_until_that_is_gone() {
        let mut t = Table::new();
        let (a, b) = (Rc::new(1), Rc::new(2));
        let (ra, rb) = (root_of(&mut t, &a), root_of(&mut t, &b));
        assert!(ra != rb && ra != SHAPE_EMPTY && root_of(&mut t, &a) == ra);
        assert_eq!(t.root_of(NO_BASE, || unreachable!()), SHAPE_EMPTY);
        let at = Rc::as_ptr(&a) as usize;
        let of_a = t.transition_from(None, ra, b"x").unwrap();
        let of_a = t.transition(&of_a, b"y", true).unwrap();
        assert_eq!((of_a.base(), of_a.find(b"y")), (at, Some(1)));
        assert_eq!(t.base(at).unwrap().upgrade().as_deref(), Some(&1));

        // The same keys on another base are another shape, which is found again.
        let to = Rc::as_ptr(&b) as usize;
        let of_b = t.rebased(&of_a, to).unwrap();
        assert_eq!((of_b.base(), of_b.find(b"y")), (to, Some(1)));
        assert!(of_b.id != of_a.id && Rc::ptr_eq(&of_b, &t.rebased(&of_a, to).unwrap()));
        assert!(Rc::ptr_eq(&of_a, &t.rebased(&of_b, at).unwrap()));
        assert_eq!((t.root_id(&of_b), t.base_of(rb)), (rb, to));
        let plain = t.rebased(&of_b, NO_BASE).unwrap();
        assert_eq!((plain.base(), plain.len(), t.root_id(&plain)), (NO_BASE, 2, SHAPE_EMPTY));
        let bare = t.without(&of_a, 1).and_then(|s| t.without(&s, 0)).unwrap();
        assert_eq!((bare.id, bare.base()), (ra, at));
        assert_eq!(t.owned_from(Some(&of_a), SHAPE_EMPTY).base(), at);
        assert_eq!(t.owned_from(None, ra).base(), at);

        // It stays for as long as its base does, whether shapes lead on from it or not.
        assert!(t.pin(of_a.id).is_some());
        let id = of_a.id;
        drop((of_a, bare, of_b));
        t.sweep();
        assert!(t.by_id(id).is_some() && root_of(&mut t, &a) == ra);
        drop(a);
        t.end_base(at);
        assert!(t.base(at).is_none() && t.by_id(ra).is_none());
        t.sweep();
        assert!(t.by_id(id).is_none(), "nothing can make objects of the pinned shape");
        let next = t.transition_from(None, ra, b"x").unwrap();
        assert_eq!(next.base(), NO_BASE);
        t.end_base(Rc::as_ptr(&b) as usize);
        assert!(t.by_id(rb).is_some());
        t.end_bases();
        assert!(t.by_id(rb).is_none());
    }

    #[test]
    fn a_shape_mints_at_most_max_transitions_children() {
        let mut t = Table::new();
        let parent = grow(&mut t, &["cap"]);
        let held: Vec<_> = (0..MAX_TRANSITIONS)
            .map(|i| t.transition(&parent, format!("c{i}").as_bytes(), true).unwrap())
            .collect();
        assert!(t.transition(&parent, b"one_more", true).is_none());
        assert!(t.transition(&parent, b"one_more", false).is_some());
        assert!(Rc::ptr_eq(&t.transition(&parent, b"c0", true).unwrap(), &held[0]));
        assert_eq!(t.census().shapes, MAX_TRANSITIONS as usize + 3);
    }
}
