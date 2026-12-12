//! Luau tables on the shared containers: the array part is a [`PackedVec`] of NaN-boxed slots
//! (keys `1..=n`, `nil` is the hole), the hash part an [`OrderedMap`] keyed by raw equality.
//!
//! Invariant: the hash part never holds the integer key `n + 1` (an append migrates the keys
//! that follow from the hash part), so the border search only looks at the array part, as
//! Luau's `luaH_getn` does. Assigning `nil` to a hash key keeps the key resumable for `next`
//! ([`OrderedMap::remove_keep_key`]); the array part never shrinks on `nil` stores.

use crate::obj::Obj;
use crate::value::{slot_obj, str_key_hash, Slot, Value};
use lumen_vm::heap::{Gc, GcBox, Visitor};
use lumen_vm::string::{ByteStr, StrCore};
use lumen_vm::table::{OrderedMap, PackedVec};
use std::cell::Cell;

/// `__mode` bits.
pub const WEAK_KEYS: u8 = 1;
pub const WEAK_VALUES: u8 = 2;

/// Metamethod events, in Luau's order (`ltm.h`); those up to [`Tm::Eq`] have their absence
/// cached in the metatable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Tm {
    Index,
    NewIndex,
    Mode,
    Namecall,
    Call,
    Iter,
    Len,
    Eq,
    Add,
    Sub,
    Mul,
    Div,
    IDiv,
    Mod,
    Pow,
    Unm,
    Lt,
    Le,
    Concat,
    Type,
    Metatable,
    ToString,
}

pub const TM_NAMES: [&str; 22] = [
    "__index",
    "__newindex",
    "__mode",
    "__namecall",
    "__call",
    "__iter",
    "__len",
    "__eq",
    "__add",
    "__sub",
    "__mul",
    "__div",
    "__idiv",
    "__mod",
    "__pow",
    "__unm",
    "__lt",
    "__le",
    "__concat",
    "__type",
    "__metatable",
    "__tostring",
];

impl Tm {
    pub fn name(self) -> &'static str {
        TM_NAMES[self as usize]
    }
    /// The event name without `__` (`add`), as arithmetic errors spell it.
    pub fn op_name(self) -> &'static str {
        &self.name()[2..]
    }
    fn key_hash(self) -> u64 {
        static HASHES: std::sync::OnceLock<[u64; 22]> = std::sync::OnceLock::new();
        HASHES.get_or_init(|| TM_NAMES.map(|n| str_key_hash(StrCore::hash_of(n.as_bytes()))))
            [self as usize]
    }
}

/// Why a raw store failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    Nil,
    NaN,
    VectorNaN,
}

impl KeyError {
    pub fn message(self) -> &'static str {
        match self {
            KeyError::Nil => "table index is nil",
            KeyError::NaN => "table index is NaN",
            KeyError::VectorNaN => "table index contains NaN",
        }
    }
}

#[derive(Default)]
pub struct Table {
    arr: PackedVec<Slot>,
    hash: OrderedMap<Value, Value>,
    pub meta: Option<Gc<Obj>>,
    /// `table.freeze`.
    pub readonly: bool,
    /// Bit per event up to [`Tm::Eq`]: known absent from this table (as a metatable).
    tm_absent: Cell<u8>,
    /// `__mode` of the metatable, refreshed before each collection.
    pub(crate) mode: u8,
}

/// The 0-based array index of an integer key `1..`.
#[inline]
fn array_index(k: &Value) -> Option<usize> {
    match k {
        Value::Num(n) if *n >= 1.0 && *n < 4294967296.0 && n.fract() == 0.0 => Some(*n as usize - 1),
        _ => None,
    }
}

fn norm_key(k: Value) -> Value {
    match k {
        // `-0 + 0` is `+0`: both zeros are one key.
        Value::Num(n) => Value::Num(n + 0.0),
        k => k,
    }
}

impl Table {
    pub fn new() -> Table {
        Table::default()
    }

    pub fn with_capacity(narr: usize, nhash: usize) -> Table {
        Table {
            arr: PackedVec::with_capacity(narr),
            hash: OrderedMap::with_capacity(nhash),
            ..Table::default()
        }
    }

    /// A table whose array part is `items` (nils included, like a constructor's list).
    pub fn from_array(items: Vec<Value>) -> Table {
        let mut arr = PackedVec::with_capacity(items.len());
        for v in items {
            arr.push(Slot::pack(v));
        }
        Table {
            arr,
            ..Table::default()
        }
    }

    /// Size of the array part (nils included).
    pub fn array_len(&self) -> usize {
        self.arr.len()
    }

    /// Live entries of the hash part.
    pub fn hash_len(&self) -> usize {
        self.hash.len()
    }

    // ---- raw reads ----------------------------------------------------------------------------

    fn find(&self, k: &Value) -> Option<usize> {
        if self.hash.is_empty() {
            return None;
        }
        self.hash.find(k.key_hash(), |e| e.raw_eq(k))
    }

    /// `rawget(t, k)`.
    pub fn get(&self, k: &Value) -> Value {
        if let Some(i) = array_index(k) {
            if let Some(s) = self.arr.get(i) {
                return s.unpack();
            }
        }
        match self.find(k) {
            Some(p) => self.hash.get(p).map_or(Value::Nil, |e| e.val.clone()),
            None => Value::Nil,
        }
    }

    /// `t[i]` for a 1-based integer.
    pub fn get_int(&self, i: i64) -> Value {
        if i >= 1 {
            if let Some(s) = self.arr.get(i as usize - 1) {
                return s.unpack();
            }
        }
        self.get(&Value::Num(i as f64))
    }

    /// `t[s]` for a string key given as bytes.
    pub fn get_str(&self, s: &[u8]) -> Value {
        self.get_str_hashed(s, str_key_hash(StrCore::hash_of(s)))
    }

    fn get_str_hashed(&self, s: &[u8], hash: u64) -> Value {
        if self.hash.is_empty() {
            return Value::Nil;
        }
        let pos = self
            .hash
            .find(hash, |k| matches!(k, Value::Str(ks) if ks.as_bytes() == s));
        pos.and_then(|p| self.hash.get(p)).map_or(Value::Nil, |e| e.val.clone())
    }

    /// The hash position of the string key `name`, trying `hint` (a position it was found at
    /// before, plus one; updated) first: the dispatch loop's field and global inline caches.
    #[inline]
    fn str_pos(&self, name: &ByteStr, hint: &Cell<u32>) -> Option<usize> {
        let same = |k: &Value| matches!(k, Value::Str(ks) if ByteStr::ptr_eq(ks, name) || ks.as_bytes() == name.as_bytes());
        let h = hint.get() as usize;
        if h != 0 {
            if let Some(e) = self.hash.get(h - 1) {
                if same(&e.key) {
                    return Some(h - 1);
                }
            }
        }
        if self.hash.is_empty() {
            return None;
        }
        let p = self.hash.find(str_key_hash(name.cached_hash()), same)?;
        hint.set(p as u32 + 1);
        Some(p)
    }

    /// `t[name]` for a string key, through the inline cache `hint` (see `str_pos`).
    #[inline]
    pub fn get_str_hint(&self, name: &ByteStr, hint: &Cell<u32>) -> Value {
        match self.str_pos(name, hint) {
            Some(p) => self.hash.get(p).map_or(Value::Nil, |e| e.val.clone()),
            None => Value::Nil,
        }
    }

    /// `rawset(t, name, v)` for a string key, through the inline cache `hint`.
    #[inline]
    pub fn set_str_hint(&mut self, name: &ByteStr, v: Value, hint: &Cell<u32>) -> Result<(), KeyError> {
        if !v.is_nil() {
            if let Some(p) = self.str_pos(name, hint) {
                if let Some(slot) = self.hash.val_mut(p) {
                    *slot = v;
                    return Ok(());
                }
            }
        }
        self.set(Value::Str(name.clone()), v)
    }

    /// The metamethod `tm` of this table used as a metatable (`nil` when absent), with the
    /// absence of the cached events remembered until the table is next written.
    pub fn get_tm(&self, tm: Tm) -> Value {
        let bit = 1u8.checked_shl(tm as u32).filter(|_| tm as u8 <= Tm::Eq as u8);
        if let Some(b) = bit {
            if self.tm_absent.get() & b != 0 {
                return Value::Nil;
            }
        }
        let v = self.get_str_hashed(tm.name().as_bytes(), tm.key_hash());
        if let (Some(b), Value::Nil) = (bit, &v) {
            self.tm_absent.set(self.tm_absent.get() | b);
        }
        v
    }

    /// Whether `tm` is known absent without a lookup (Luau's `fastnotm`).
    pub fn tm_known_absent(&self, tm: Tm) -> bool {
        tm as u8 <= Tm::Eq as u8 && self.tm_absent.get() & (1 << tm as u8) != 0
    }

    // ---- raw writes ---------------------------------------------------------------------------

    /// `rawset(t, k, v)`; `readonly` is the caller's check.
    pub fn set(&mut self, k: Value, v: Value) -> Result<(), KeyError> {
        if let Some(i) = array_index(&k) {
            if i < self.arr.len() {
                self.arr[i] = Slot::pack(v);
                return Ok(());
            }
            if i == self.arr.len() && self.find(&k).is_none() {
                if !v.is_nil() {
                    self.arr.push(Slot::pack(v));
                    self.migrate();
                }
                return Ok(());
            }
        }
        match &k {
            Value::Nil => return Err(KeyError::Nil),
            Value::Num(n) if n.is_nan() => return Err(KeyError::NaN),
            Value::Vector(x) if x.has_nan() => return Err(KeyError::VectorNaN),
            Value::Str(_) => self.tm_absent.set(0),
            _ => {}
        }
        let k = norm_key(k);
        match self.find(&k) {
            Some(p) => {
                if v.is_nil() {
                    self.hash.remove_keep_key(p);
                } else if let Some(slot) = self.hash.val_mut(p) {
                    *slot = v;
                }
            }
            None if !v.is_nil() => {
                let h = k.key_hash();
                self.hash.insert_new(h, k, v);
            }
            None => {}
        }
        Ok(())
    }

    /// `t[i] = v` for a 1-based integer.
    pub fn set_int(&mut self, i: i64, v: Value) {
        let _ = self.set(Value::Num(i as f64), v);
    }

    pub fn set_str(&mut self, k: &str, v: Value) {
        let _ = self.set(Value::str(k), v);
    }

    /// Move the keys `n + 1, n + 2, ..` from the hash part onto the end of the array part.
    fn migrate(&mut self) {
        while !self.hash.is_empty() {
            let k = Value::Num((self.arr.len() + 1) as f64);
            let Some(p) = self.find(&k) else { break };
            let Some(e) = self.hash.remove(p) else { break };
            self.arr.push(Slot::pack(e.val));
        }
    }

    /// Append to the array part (`table.insert(t, v)` once the border is the array's end).
    pub fn push(&mut self, v: Value) {
        let n = self.len();
        self.set_int(n as i64 + 1, v);
    }

    /// `table.clear`: drop every entry, keep the metatable.
    /// Remove every entry, keeping the array part's size (as `luaH_clear`).
    pub fn clear(&mut self) {
        let n = self.arr.len();
        let arr = std::mem::take(&mut self.arr);
        let hash = self.hash.take_all();
        self.tm_absent.set(0);
        drop((arr, hash));
        for _ in 0..n {
            self.arr.push(Slot::pack(Value::Nil));
        }
    }

    /// A shallow copy (`table.clone`): entries and metatable, not `readonly`.
    pub fn shallow_clone(&self) -> Table {
        let mut hash = OrderedMap::with_capacity(self.hash.len());
        for e in self.hash.iter() {
            hash.insert_new(e.hash, e.key.clone(), e.val.clone());
        }
        Table {
            arr: self.arr.clone(),
            hash,
            meta: self.meta.clone(),
            readonly: false,
            tm_absent: Cell::new(0),
            mode: 0,
        }
    }

    // ---- length and traversal -----------------------------------------------------------------

    /// `#t` without `__len`: a border of the array part, found as Luau finds it.
    pub fn len(&self) -> usize {
        let j = self.arr.len();
        if j == 0 || !self.arr[j - 1].is_hole() {
            return j;
        }
        // Khuong & Morin's branchless binary search, as `luaH_getn`.
        let mut base = 0usize;
        let mut rest = j;
        loop {
            let half = rest >> 1;
            if half == 0 {
                break;
            }
            if !self.arr[base + half].is_hole() {
                base += half;
            }
            rest -= half;
        }
        base + usize::from(!self.arr[base].is_hole())
    }

    pub fn is_empty(&self) -> bool {
        self.hash.is_empty() && self.arr.iter().all(Slot::is_hole)
    }

    /// `next(t, k)`: the entry after `k` (`nil` starts), `Ok(None)` at the end, `Err` for a key
    /// that is not in the table.
    #[allow(clippy::result_unit_err)]
    pub fn next(&self, k: &Value) -> Result<Option<(Value, Value)>, ()> {
        let mut i = match k {
            Value::Nil => 0,
            k => match array_index(k) {
                Some(i) if i < self.arr.len() => i + 1,
                _ => {
                    let pos = self.hash.next_after_key(k.key_hash(), |e| e.raw_eq(k))?;
                    return Ok(pos.and_then(|p| self.hash.get(p)).map(|e| (e.key.clone(), e.val.clone())));
                }
            },
        };
        while i < self.arr.len() {
            if !self.arr[i].is_hole() {
                return Ok(Some((Value::Num((i + 1) as f64), self.arr[i].unpack())));
            }
            i += 1;
        }
        Ok(self
            .hash
            .next_live(0)
            .and_then(|p| self.hash.get(p))
            .map(|e| (e.key.clone(), e.val.clone())))
    }

    /// Every entry, array part first (a snapshot; for natives that walk a table).
    pub fn entries(&self) -> Vec<(Value, Value)> {
        let mut out = Vec::with_capacity(self.arr.len() + self.hash.len());
        for (i, s) in self.arr.iter().enumerate() {
            if !s.is_hole() {
                out.push((Value::Num((i + 1) as f64), s.unpack()));
            }
        }
        out.extend(self.hash.iter().map(|e| (e.key.clone(), e.val.clone())));
        out
    }

    /// The first index after `start` (1-based) whose value raw-equals `v` (`table.find`).
    pub fn find_value(&self, v: &Value, start: usize) -> Option<usize> {
        let mut i = start.max(1);
        loop {
            let x = self.get_int(i as i64);
            if x.is_nil() {
                return None;
            }
            if x.raw_eq(v) {
                return Some(i);
            }
            i += 1;
        }
    }

    // ---- collector ----------------------------------------------------------------------------

    /// Positions: the array slots, then the hash slots (dead keys included).
    pub(crate) fn trace<V: Visitor<Obj>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            if let Some(m) = &self.meta {
                v.strong(m);
            }
        }
        let na = self.arr.len();
        let total = na + self.hash.slots();
        let end = total.min(from.saturating_add(limit));
        let weak_k = self.mode & WEAK_KEYS != 0;
        let weak_v = self.mode & WEAK_VALUES != 0;
        for pos in from..end {
            if pos < na {
                if let Some(g) = slot_obj(&self.arr[pos]) {
                    let g: &GcBox<Obj> = &g;
                    if weak_v {
                        v.weak(g)
                    } else {
                        v.strong(g)
                    }
                }
                continue;
            }
            let hp = pos - na;
            let Some(key) = self.hash.key_at(hp) else { continue };
            let Some(e) = self.hash.get(hp) else {
                // A dead key: counted, never keeps its object.
                if let Some(g) = key.as_obj() {
                    v.weak(g);
                }
                continue;
            };
            let ko = e.key.as_obj();
            match ko {
                Some(k) if weak_k => v.weak(k),
                Some(k) => v.strong(k),
                None => {}
            }
            if let Some(val) = e.val.as_obj() {
                // Luau has no ephemerons: a weak-keyed table's values are strong (`traversetable`).
                if weak_v {
                    v.weak(val)
                } else {
                    v.strong(val)
                }
            }
        }
        (end < total).then_some(end)
    }

    pub(crate) fn sweep_weak(&mut self, mut is_garbage: impl FnMut(&GcBox<Obj>) -> bool) {
        let weak_k = self.mode & WEAK_KEYS != 0;
        let weak_v = self.mode & WEAK_VALUES != 0;
        if weak_v {
            for i in 0..self.arr.len() {
                if slot_obj(&self.arr[i]).is_some_and(|g| is_garbage(&g)) {
                    self.arr[i] = Slot::pack(Value::Nil);
                }
            }
        }
        let mut gone = Vec::new();
        for pos in 0..self.hash.slots() {
            let Some(key) = self.hash.key_at(pos) else { continue };
            let dead_key = key.as_obj().is_some_and(|g| is_garbage(g));
            match self.hash.get(pos) {
                None => {
                    if dead_key {
                        gone.push(pos);
                    }
                }
                Some(e) => {
                    let val_dead = e.val.as_obj().is_some_and(|g| is_garbage(g));
                    if (weak_k && dead_key) || (weak_v && val_dead) {
                        gone.push(pos);
                    }
                }
            }
        }
        for pos in gone {
            // A live entry leaves a tombstone, a dead key is unlinked.
            self.hash.remove(pos);
        }
    }

    pub(crate) fn clear_refs(&mut self) {
        let meta = self.meta.take();
        self.clear();
        self.arr = Default::default();
        drop(meta);
    }
}
