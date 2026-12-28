//! Luau tables, laid out as `ltable.cpp` lays them out: an array part (a [`PackedVec`] of
//! NaN-boxed slots, `nil` is the hole) and a power-of-two node vector with Brent-style chained
//! scatter, the same hash functions, `lastfree` allocation and `rehash` sizing. Scripts rely
//! on the resulting `next` order (Luau keeps it stable across versions), so it is reproduced
//! exactly.

use crate::obj::Obj;
use crate::value::{is_boxed, slot_obj, slot_str, Slot, Value};
use lumen_vm::footprint::{self, block};
use lumen_vm::heap::{Gc, GcBox, Visitor};
use lumen_vm::string::{ByteStr, StrCore};
use lumen_vm::table::PackedVec;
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
}

/// Why a raw store failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    Nil,
    NaN,
    VectorNaN,
    Overflow,
    Memory,
}

impl KeyError {
    pub fn message(self) -> &'static str {
        match self {
            KeyError::Nil => "table index is nil",
            KeyError::NaN => "table index is NaN",
            KeyError::VectorNaN => "table index contains NaN",
            KeyError::Overflow => "table overflow",
            KeyError::Memory => "not enough memory",
        }
    }

    /// The error a failed store raises (running out of memory has no position).
    pub fn error(self) -> crate::LuauError {
        match self {
            KeyError::Memory => crate::LuauError::thrown(Value::str(self.message())),
            e => crate::LuauError::rt(e.message()),
        }
    }
}

/// The most slots either part may have (`MAXSIZE`).
const MAX_BITS: u32 = 26;
const MAX_SIZE: usize = 1 << MAX_BITS;

/// A hash node (`LuaNode`): `next` is the offset of the next node of the chain (0: none).
#[derive(Clone, Default)]
struct Node {
    key: Value,
    val: Value,
    next: i32,
    /// `key_hash(key)`, kept so resizes and collisions do not hash again.
    hash: u32,
}

/// The light-userdata tag of a dead key: a key whose object was collected while its value was
/// `nil` (Luau's `LUA_TDEADKEY`). The pointer is the object's identity, so `next` can still
/// continue from it.
const DEAD_KEY: u8 = 255;

#[derive(Default)]
pub struct Table {
    arr: PackedVec<Slot>,
    /// The hash part, `1 << lsizenode` nodes; empty for Luau's shared `dummynode`.
    nodes: Vec<Node>,
    lsizenode: u8,
    /// Luau's `lastfree` / `aboundary` union: with a hash part, every free node is below
    /// `lastfree`; without one, a negative value caches the array border.
    lastfree: Cell<i32>,
    pub meta: Option<Gc<Obj>>,
    /// `table.freeze`.
    pub readonly: bool,
    /// As a function environment, imports resolved at load stay valid (`safeenv`).
    pub safeenv: bool,
    /// Bit per event up to [`Tm::Eq`]: known absent from this table (as a metatable).
    tm_absent: Cell<u8>,
    /// `__mode` of the metatable, refreshed before each collection.
    pub(crate) mode: u8,
}

/// `luaS_hash`: Luau's string hash (Lua 5.1's for strings under 32 bytes).
pub fn luau_str_hash(s: &[u8]) -> u32 {
    let (mut a, mut b) = (0u32, 0u32);
    let mut h = s.len() as u32;
    let mut s = s;
    while s.len() >= 32 {
        let w = |i: usize| u32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]]);
        a = a.wrapping_add(w(0));
        b = b.wrapping_add(w(4));
        h = h.wrapping_add(w(8));
        a ^= h;
        a = a.wrapping_sub(h.rotate_right(14));
        b ^= a;
        b = b.wrapping_sub(a.rotate_right(11));
        h ^= b;
        h = h.wrapping_sub(b.rotate_right(25));
        s = &s[12..];
    }
    for &c in s.iter().rev() {
        h ^= (h << 5).wrapping_add(h >> 2).wrapping_add(c as u32);
    }
    h
}

/// `hashpointer`'s mix of an address.
fn pointer_hash(p: usize) -> u32 {
    let mut h = p as u32;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

/// `hashnum`.
fn num_hash(n: f64) -> u32 {
    let bits = n.to_bits();
    let mut h1 = bits as u32;
    let mut h2 = (bits >> 32) as u32 & 0x7fff_ffff;
    const M: u32 = 0x5bd1_e995;
    h1 ^= h2 >> 18;
    h1 = h1.wrapping_mul(M);
    h2 ^= h1 >> 22;
    h2 = h2.wrapping_mul(M);
    h1 ^= h2 >> 17;
    h1 = h1.wrapping_mul(M);
    h2 ^= h1 >> 19;
    h2 = h2.wrapping_mul(M);
    let _ = h1;
    h2
}

/// `hashvec` (3 `f32` components).
fn vec_hash(v: &crate::value::Vec3) -> u32 {
    let c = |f: f32| {
        let mut i = f.to_bits();
        if i == 0x8000_0000 {
            i = 0;
        }
        i ^ (i >> 17)
    };
    c(v.x).wrapping_mul(73_856_093) ^ c(v.y).wrapping_mul(19_349_663) ^ c(v.z).wrapping_mul(83_492_791)
}

/// The hash `mainposition` reduces to a node index.
fn key_hash(k: &Value) -> u32 {
    match k {
        Value::Num(n) => num_hash(*n),
        Value::Vector(v) => vec_hash(v),
        Value::Str(s) => luau_str_hash(s.as_bytes()),
        Value::Bool(b) => *b as u32,
        Value::LightUserdata(_, p) => pointer_hash(*p),
        v => pointer_hash(v.identity()),
    }
}

/// `luai_num2int` then the exactness check: the integer `n` is, if any.
#[inline]
fn int_key(n: f64) -> Option<i32> {
    let i = n as i32;
    (i as f64 == n).then_some(i)
}

/// The 0-based array index of an integer key `1..`.
#[inline]
fn array_index(k: &Value) -> Option<usize> {
    match k {
        Value::Num(n) => Some(lumen_common::float::exact_u32(*n)?.checked_sub(1)? as usize),
        _ => None,
    }
}

fn ceil_log2(x: usize) -> u32 {
    if x <= 1 {
        0
    } else {
        usize::BITS - (x - 1).leading_zeros()
    }
}

/// Whether node key `nk` is `k` for `next` (a dead key matches its object's identity).
fn next_key_eq(nk: &Value, k: &Value) -> bool {
    match nk {
        Value::LightUserdata(DEAD_KEY, p) => k.as_obj().is_some() && k.identity() == *p,
        nk => nk.raw_eq(k),
    }
}

/// Offsets inside a [`Table`] native code reads (`Lang::JIT_TABLE`): the array part (a
/// `PackedVec`), the metatable (a nullable pointer word), the frozen flag, the hash part (a
/// `Vec<Node>`; field inline caches hold a node index plus one) and the known-absent
/// metamethod bits (cleared by a write).
#[cfg(feature = "jit")]
pub const JIT_ARR: usize = std::mem::offset_of!(Table, arr);
#[cfg(feature = "jit")]
pub const JIT_META: usize = std::mem::offset_of!(Table, meta);
#[cfg(feature = "jit")]
pub const JIT_READONLY: usize = std::mem::offset_of!(Table, readonly);
#[cfg(feature = "jit")]
pub const JIT_NODES: usize = std::mem::offset_of!(Table, nodes);
#[cfg(feature = "jit")]
pub const JIT_TM_ABSENT: usize = std::mem::offset_of!(Table, tm_absent);
#[cfg(feature = "jit")]
pub const JIT_NODE_SIZE: usize = std::mem::size_of::<Node>();
#[cfg(feature = "jit")]
pub const JIT_NODE_KEY: usize = std::mem::offset_of!(Node, key);
#[cfg(feature = "jit")]
pub const JIT_NODE_VAL: usize = std::mem::offset_of!(Node, val);
#[cfg(feature = "jit")]
const _: () = assert!(std::mem::size_of::<Option<Gc<Obj>>>() == 8 && std::mem::size_of::<bool>() == 1);

impl Table {
    pub fn new() -> Table {
        Table::default()
    }

    /// `luaH_new(narray, nhash)`: an array part of `narray` nils and room for `nhash` keys.
    pub fn with_capacity(narr: usize, nhash: usize) -> Table {
        Self::try_filled(narr.min(MAX_SIZE), nhash, &Value::Nil).expect("table allocation")
    }

    /// Actual backing-store bytes for a constructor, including hash rounding.
    pub(crate) fn storage_bytes(narr: usize, nhash: usize) -> Result<usize, KeyError> {
        if narr > MAX_SIZE || nhash > MAX_SIZE {
            return Err(KeyError::Overflow);
        }
        let nodes = if nhash == 0 { 0 } else { nhash.next_power_of_two() };
        let arr = narr.checked_mul(std::mem::size_of::<Slot>()).ok_or(KeyError::Overflow)?;
        nodes.checked_mul(std::mem::size_of::<Node>())
            .and_then(|bytes| arr.checked_add(bytes))
            .ok_or(KeyError::Overflow)
    }

    /// Build directly in packed storage. In particular table.create does not
    /// need a temporary vector of full-width Values alongside its final array.
    pub(crate) fn try_filled(narr: usize, nhash: usize, fill: &Value) -> Result<Table, KeyError> {
        let mut arr = Vec::new();
        if narr != 0 {
            arr.try_reserve_exact(narr).map_err(|_| KeyError::Memory)?;
            arr.resize(narr, Slot::pack(fill.clone()));
        }
        let mut t = Table { arr: arr.into(), ..Table::default() };
        t.set_node_vector(Self::new_nodes(nhash)?);
        footprint::count(t.bytes());
        Ok(t)
    }

    /// A table whose array part is `items` (nils included, like a constructor's list).
    pub fn from_array(items: Vec<Value>) -> Table {
        let mut arr = PackedVec::with_capacity(items.len());
        for v in items {
            arr.push(Slot::pack(v));
        }
        let t = Table { arr, ..Table::default() };
        footprint::count(t.bytes());
        t
    }

    /// The bytes of both parts, without what the values in them hold.
    pub(crate) fn bytes(&self) -> usize {
        block(self.arr.buffer_bytes()) + block(self.nodes.capacity() * std::mem::size_of::<Node>())
    }

    /// Hand every string and every table in it to `text` and `table`. How many slots have a box.
    pub(crate) fn each(&self, mut text: impl FnMut(&StrCore), mut table: impl FnMut(&Gc<Obj>)) -> usize {
        let mut boxes = 0;
        for slot in self.arr.iter() {
            if let Some(s) = slot_str(slot) {
                text(s.core());
            } else if is_boxed(slot) {
                boxes += 1;
            } else if let Some(g) = slot_obj(slot).filter(|_| crate::value::is_table(slot)) {
                table(&g);
            }
        }
        for value in self.nodes.iter().flat_map(|n| [&n.key, &n.val]) {
            match value {
                Value::Str(s) => text(s.core()),
                Value::Table(g) => table(g),
                _ => {}
            }
        }
        self.meta.iter().for_each(table);
        boxes
    }

    /// Size of the array part (nils included).
    pub fn array_len(&self) -> usize {
        self.arr.len()
    }

    /// The values of `t[1]` to `t[#t]`.
    pub fn items(&self) -> Vec<Value> {
        let n = self.len();
        match self.arr.get(..n) {
            Some(all) => all.iter().map(|s| s.unpack()).collect(),
            None => (1..=n as i64).map(|i| self.get_int(i)).collect(),
        }
    }

    /// Size of the hash part (nodes, used or not).
    pub fn hash_len(&self) -> usize {
        self.nodes.len()
    }

    fn new_nodes(size: usize) -> Result<Vec<Node>, KeyError> {
        let mut nodes = Vec::new();
        if size != 0 {
            let n = size.checked_next_power_of_two().ok_or(KeyError::Overflow)?;
            nodes.try_reserve_exact(n).map_err(|_| KeyError::Memory)?;
            nodes.resize_with(n, Node::default);
        }
        Ok(nodes)
    }

    fn set_node_vector(&mut self, nodes: Vec<Node>) {
        self.lsizenode = ceil_log2(nodes.len()) as u8;
        self.lastfree.set(nodes.len() as i32);
        self.nodes = nodes;
    }

    #[inline]
    fn main_position(&self, k: &Value) -> usize {
        key_hash(k) as usize & (self.nodes.len() - 1)
    }

    // ---- raw reads ----------------------------------------------------------------------------

    /// The node holding key `k` (`chainsearch`).
    fn find(&self, k: &Value) -> Option<usize> {
        if self.nodes.is_empty() {
            return None;
        }
        let h = key_hash(k);
        let mut n = h as usize & (self.nodes.len() - 1);
        loop {
            let node = &self.nodes[n];
            if node.hash == h && node.key.raw_eq(k) {
                return Some(n);
            }
            if node.next == 0 {
                return None;
            }
            n = (n as i64 + node.next as i64) as usize;
        }
    }

    /// The node of string key `s`.
    fn find_str(&self, s: &[u8]) -> Option<usize> {
        if self.nodes.is_empty() {
            return None;
        }
        let h = luau_str_hash(s);
        let mut n = h as usize & (self.nodes.len() - 1);
        loop {
            let node = &self.nodes[n];
            if node.hash == h && matches!(&node.key, Value::Str(ks) if ks.as_bytes() == s) {
                return Some(n);
            }
            if node.next == 0 {
                return None;
            }
            n = (n as i64 + node.next as i64) as usize;
        }
    }

    /// `rawget(t, k)`.
    pub fn get(&self, k: &Value) -> Value {
        if let Some(i) = array_index(k) {
            if let Some(s) = self.arr.get(i) {
                return s.unpack();
            }
        }
        match self.find(k) {
            Some(p) => self.nodes[p].val.clone(),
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
        self.find_str(s).map_or(Value::Nil, |p| self.nodes[p].val.clone())
    }

    /// The node of the string key `name`, trying `hint` (a node it was found at before, plus
    /// one; updated) first: the dispatch loop's field and global inline caches.
    #[inline]
    fn str_pos(&self, name: &ByteStr, hint: &Cell<u32>) -> Option<usize> {
        let h = hint.get() as usize;
        if h != 0 {
            if let Some(n) = self.nodes.get(h - 1) {
                if matches!(&n.key, Value::Str(ks) if ByteStr::ptr_eq(ks, name)) {
                    return Some(h - 1);
                }
            }
        }
        let p = self.find_str(name.as_bytes())?;
        hint.set(p as u32 + 1);
        Some(p)
    }

    /// `t[name]` for a string key, through the inline cache `hint` (see `str_pos`).
    #[inline]
    pub fn get_str_hint(&self, name: &ByteStr, hint: &Cell<u32>) -> Value {
        match self.str_pos(name, hint) {
            Some(p) => self.nodes[p].val.clone(),
            None => Value::Nil,
        }
    }

    /// `rawset(t, name, v)` for a string key, through the inline cache `hint`.
    #[inline]
    pub fn set_str_hint(&mut self, name: &ByteStr, v: Value, hint: &Cell<u32>) -> Result<(), KeyError> {
        if let Some(p) = self.str_pos(name, hint) {
            self.tm_absent.set(0);
            self.nodes[p].val = v;
            return Ok(());
        }
        self.set(Value::Str(name.clone()), v)
    }

    /// As [`Table::set_str_hint`], when the table has a value for `name`; false when not.
    #[inline]
    pub fn replace_str_hint(&mut self, name: &ByteStr, v: &Value, hint: &Cell<u32>) -> bool {
        match self.str_pos(name, hint) {
            Some(p) if !self.nodes[p].val.is_nil() => {
                self.tm_absent.set(0);
                self.nodes[p].val = v.clone();
                true
            }
            _ => false,
        }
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
        let v = self.get_str(tm.name().as_bytes());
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

    /// `rawset(t, k, v)` (`luaH_set`; a new key is inserted even for `nil`, as upstream);
    /// `readonly` is the caller's check.
    pub fn set(&mut self, k: Value, v: Value) -> Result<(), KeyError> {
        if let Some(i) = array_index(&k) {
            if i < self.arr.len() {
                self.arr[i] = Slot::pack(v);
                return Ok(());
            }
        }
        let k = match k {
            Value::Nil => return Err(KeyError::Nil),
            Value::Num(n) if n.is_nan() => return Err(KeyError::NaN),
            // `-0 + 0` is `+0`: both zeros are one key.
            Value::Num(n) => Value::Num(n + 0.0),
            Value::Vector(x) if x.has_nan() => return Err(KeyError::VectorNaN),
            k => k,
        };
        self.tm_absent.set(0);
        if let Some(p) = self.find(&k) {
            self.nodes[p].val = v;
            return Ok(());
        }
        let int = match &k {
            Value::Num(n) => int_key(*n),
            _ => None,
        };
        match self.new_key(k, int)? {
            Slot2::Array(i) => self.arr[i] = Slot::pack(v),
            Slot2::Node(n) => self.nodes[n].val = v,
        }
        Ok(())
    }

    /// `t[i] = v` for a 1-based integer (`luaH_setnum`).
    pub fn set_int(&mut self, i: i64, v: Value) {
        let _ = self.set(Value::Num(i as f64), v);
    }

    /// Replace the string keys by the shared objects of their texts.
    pub(crate) fn share_names(&mut self, names: &mut lumen_vm::table::Names<ByteStr>) {
        for node in &mut self.nodes {
            if let Value::Str(k) = &mut node.key {
                *k = names.of(k);
            }
        }
    }

    pub fn set_str(&mut self, k: &str, v: Value) {
        let _ = self.set(Value::str(k), v);
    }

    /// `SETLIST`: store `vals` at `first..` (1-based), growing the array part to hold them.
    pub fn set_list(&mut self, first: usize, vals: impl ExactSizeIterator<Item = Value>) -> Result<(), KeyError> {
        let start = first.checked_sub(1).ok_or(KeyError::Overflow)?;
        let last = start.checked_add(vals.len()).ok_or(KeyError::Overflow)?;
        if vals.len() > 0 && last > self.arr.len() {
            if last > MAX_SIZE {
                return Err(KeyError::Overflow);
            }
            self.resize_array(last)?;
        }
        for (j, v) in vals.enumerate() {
            self.arr[start + j] = Slot::pack(v);
        }
        Ok(())
    }

    /// `newkeytagged`: the place for the new key `k` (`int`: `k` as an integer).
    fn new_key(&mut self, k: Value, int: Option<i32>) -> Result<Slot2, KeyError> {
        if let Some(ik) = int {
            if ik as i64 == self.arr.len() as i64 + 1 {
                self.rehash(Some(ik))?;
                if (ik as usize).wrapping_sub(1) < self.arr.len() {
                    return Ok(Slot2::Array(ik as usize - 1));
                }
                return self.new_key(k, int);
            }
        }
        let h = key_hash(&k);
        let main = (!self.nodes.is_empty()).then(|| h as usize & (self.nodes.len() - 1));
        let mp = match main {
            Some(mp) if self.nodes[mp].val.is_nil() => mp,
            _ => {
                // The main position is taken, or there is no hash part (Luau's `dummynode`).
                let (Some(mp), Some(n)) = (main, self.free_pos()) else {
                    self.rehash(int)?;
                    if let Some(ik) = int {
                        if (ik as usize).wrapping_sub(1) < self.arr.len() {
                            return Ok(Slot2::Array(ik as usize - 1));
                        }
                    }
                    return self.new_key(k, int);
                };
                self.colliding_key(mp, n)
            }
        };
        self.nodes[mp].key = k;
        self.nodes[mp].hash = h;
        Ok(Slot2::Node(mp))
    }

    /// `getfreepos`.
    fn free_pos(&mut self) -> Option<usize> {
        while self.lastfree.get() > 0 {
            self.lastfree.set(self.lastfree.get() - 1);
            let n = self.lastfree.get() as usize;
            if self.nodes[n].key.is_nil() {
                return Some(n);
            }
        }
        None
    }

    /// `newcollidingkey`: make room at main position `mp` (taken) using free node `n`; the node
    /// the new key goes to.
    fn colliding_key(&mut self, mp: usize, n: usize) -> usize {
        let other = self.nodes[mp].hash as usize & (self.nodes.len() - 1);
        if other != mp {
            // The colliding node is out of its main position: move it to the free node.
            let mut prev = other;
            while (prev as i64 + self.nodes[prev].next as i64) as usize != mp {
                prev = (prev as i64 + self.nodes[prev].next as i64) as usize;
            }
            self.nodes[prev].next = (n as i64 - prev as i64) as i32;
            let moved = std::mem::take(&mut self.nodes[mp]);
            self.nodes[n] = moved;
            if self.nodes[n].next != 0 {
                self.nodes[n].next += (mp as i64 - n as i64) as i32;
            }
            self.nodes[mp].next = 0;
            self.nodes[mp].val = Value::Nil;
            mp
        } else {
            // The colliding node is in its main position: the new key goes to the free node.
            if self.nodes[mp].next != 0 {
                self.nodes[n].next = ((mp as i64 + self.nodes[mp].next as i64) - n as i64) as i32;
            }
            self.nodes[mp].next = (n as i64 - mp as i64) as i32;
            n
        }
    }

    /// `reinsertkey`: place `k` during a resize (no nested rehash).
    fn reinsert(&mut self, k: Value, v: Value, h: u32, check_array: bool) {
        if check_array {
            if let Value::Num(n) = &k {
                if let Some(i) = int_key(*n) {
                    if (i as usize).wrapping_sub(1) < self.arr.len() {
                        self.arr[i as usize - 1] = Slot::pack(v);
                        return;
                    }
                }
            }
        }
        let mut mp = h as usize & (self.nodes.len() - 1);
        if !self.nodes[mp].val.is_nil() {
            let n = self.free_pos().expect("a free node during a resize");
            mp = self.colliding_key(mp, n);
        }
        let node = &mut self.nodes[mp];
        node.key = k;
        node.val = v;
        node.hash = h;
    }

    /// `resize(nasize, nhsize)`.
    fn resize(&mut self, nasize: usize, nhsize: usize) -> Result<(), KeyError> {
        if nasize > MAX_SIZE || nhsize > MAX_SIZE {
            return Err(KeyError::Overflow);
        }
        // With upstream's sizes of slots and nodes.
        let node_bytes = if nhsize == 0 { 0 } else { (1usize << ceil_log2(nhsize)) * 32 };
        let arr_bytes = if nasize != self.arr.len() { nasize * 16 } else { 0 };
        if crate::memory::refuses(arr_bytes.max(node_bytes)) {
            return Err(KeyError::Memory);
        }
        footprint::count(node_bytes / 32 * std::mem::size_of::<Node>() + arr_bytes / 2);
        let new_nodes = Self::new_nodes(nhsize)?;
        let old_arr_len = self.arr.len();
        if nasize > old_arr_len {
            // Luau arrays always own a heap buffer. Reuse it and restore it
            // on a failed reservation before changing any table entries.
            let mut arr = std::mem::take(&mut self.arr).into_vec(0);
            let growth = arr.try_reserve_exact(nasize - old_arr_len);
            self.arr = arr.into();
            growth.map_err(|_| KeyError::Memory)?;
            self.arr.resize_with(nasize, || Slot::pack(Value::Nil));
        }
        let old_nodes = std::mem::take(&mut self.nodes);
        self.set_node_vector(new_nodes);
        if nasize < old_arr_len {
            // Reinsert in the original order directly from the old tail.
            // A second vector of full-width Values could exceed the budget.
            for i in nasize..old_arr_len {
                let s = &self.arr[i];
                if !s.is_hole() {
                    let k = Value::Num((i + 1) as f64);
                    let h = key_hash(&k);
                    self.reinsert(k, s.unpack(), h, false);
                }
            }
            self.arr.truncate(nasize);
        }
        for node in old_nodes.into_iter().rev() {
            if !node.val.is_nil() {
                self.reinsert(node.key, node.val, node.hash, true);
            }
        }
        Ok(())
    }

    /// `adjustasize`: grow `size` until the border is inside the array part.
    fn adjust_asize(&self, mut size: usize, extra_int_key: Option<i32>) -> usize {
        let tbound = !self.nodes.is_empty() || size < self.arr.len();
        loop {
            let next = size + 1;
            let is_extra = extra_int_key.is_some_and(|k| k as i64 == next as i64);
            if is_extra || (tbound && !self.get_int(next as i64).is_nil()) {
                size += 1;
            } else {
                return size;
            }
        }
    }

    /// `luaH_resizearray`.
    pub fn resize_array(&mut self, nasize: usize) -> Result<(), KeyError> {
        let nsize = self.nodes.len();
        let asize = self.adjust_asize(nasize, None);
        self.resize(asize, nsize)
    }

    /// `rehash`: new sizes for both parts after a failed insert of a key (`int`: an integer key).
    fn rehash(&mut self, int: Option<i32>) -> Result<(), KeyError> {
        let Some(newint) = int else {
            let used = self.nodes.iter().filter(|n| !n.val.is_nil()).count();
            return self.resize(self.arr.len(), used + 1);
        };
        let mut nums = [0usize; MAX_BITS as usize + 1];
        let mut nasize = 0usize;
        let mut total = 0usize;
        if !self.arr.is_empty() {
            // `numusearray`
            let mut i = 1usize;
            let mut ttlg = 1usize;
            for lg in 0..=MAX_BITS as usize {
                let mut lim = ttlg;
                if lim > self.arr.len() {
                    lim = self.arr.len();
                    if i > lim {
                        break;
                    }
                }
                let mut lc = 0;
                while i <= lim {
                    if !self.arr[i - 1].is_hole() {
                        lc += 1;
                    }
                    i += 1;
                }
                nums[lg] += lc;
                nasize += lc;
                ttlg *= 2;
            }
            total = nasize;
        }
        // `numusehash`
        for n in self.nodes.iter().rev() {
            if !n.val.is_nil() {
                if let Value::Num(x) = n.key {
                    if let Some(k) = int_key(x) {
                        if k > 0 && k as usize <= MAX_SIZE {
                            nums[ceil_log2(k as usize) as usize] += 1;
                            nasize += 1;
                        }
                    }
                }
                total += 1;
            }
        }
        if newint > 0 && newint as usize <= MAX_SIZE {
            nums[ceil_log2(newint as usize) as usize] += 1;
            nasize += 1;
        }
        total += 1;
        // `computesizes`
        let (mut a, mut na, mut n) = (0usize, 0usize, 0usize);
        let mut twotoi = 1usize;
        let mut i = 0usize;
        while twotoi / 2 < nasize {
            if nums[i] > 0 {
                a += nums[i];
                if a > twotoi / 2 {
                    n = twotoi;
                    na = a;
                }
            }
            if a == nasize {
                break;
            }
            i += 1;
            twotoi *= 2;
        }
        let mut nasize = n;
        let mut nh = total - na;
        let nadjusted = self.adjust_asize(nasize, Some(newint));
        let aextra = nadjusted - nasize;
        if aextra != 0 {
            nh -= aextra.min(nh);
            nasize = nadjusted + aextra;
            nasize = self.adjust_asize(nasize, Some(newint));
        }
        self.resize(nasize, nh)
    }

    /// Append to the array part (`table.insert(t, v)` once the border is the array's end).
    pub fn push(&mut self, v: Value) {
        let n = self.len();
        self.set_int(n as i64 + 1, v);
    }

    /// `table.clear` (`luaH_clear`): every entry goes, both parts keep their size.
    pub fn clear(&mut self) {
        for i in 0..self.arr.len() {
            self.arr[i] = Slot::pack(Value::Nil);
        }
        if self.nodes.is_empty() {
            self.maybe_set_aboundary(0);
        } else {
            let old = std::mem::take(&mut self.nodes);
            self.nodes = vec![Node::default(); old.len()];
            self.lastfree.set(self.nodes.len() as i32);
            drop(old);
        }
        self.tm_absent.set(0);
    }

    /// A shallow copy (`table.clone`, `luaH_clone`): entries and metatable, not `readonly`.
    pub fn shallow_clone(&self) -> Table {
        footprint::count(self.bytes());
        let t = Table {
            arr: self.arr.clone(),
            nodes: self.nodes.clone(),
            lsizenode: self.lsizenode,
            lastfree: Cell::new(if self.nodes.is_empty() { 0 } else { self.lastfree.get() }),
            meta: self.meta.clone(),
            readonly: false,
            safeenv: false,
            tm_absent: Cell::new(0),
            mode: 0,
        };
        if self.nodes.is_empty() && !self.arr.is_empty() {
            let b = self.aboundary();
            t.maybe_set_aboundary(b);
        }
        t
    }

    // ---- length and traversal -----------------------------------------------------------------

    fn aboundary(&self) -> usize {
        if self.lastfree.get() < 0 {
            (-self.lastfree.get()) as usize
        } else {
            self.arr.len()
        }
    }

    fn maybe_set_aboundary(&self, b: usize) {
        if self.lastfree.get() <= 0 {
            self.lastfree.set(-(b as i32));
        }
    }

    fn arr_nil(&self, i: usize) -> bool {
        self.arr[i].is_hole()
    }

    /// `updateaboundary`.
    fn update_aboundary(&self, b: usize) -> usize {
        let size = self.arr.len();
        if b < size && self.arr_nil(b - 1) {
            if b >= 2 && !self.arr_nil(b - 2) {
                self.maybe_set_aboundary(b - 1);
                return b - 1;
            }
        } else if b + 1 < size && !self.arr_nil(b) && self.arr_nil(b + 1) {
            self.maybe_set_aboundary(b + 1);
            return b + 1;
        }
        0
    }

    /// `#t` without `__len` (`luaH_getn`, with its cached border).
    pub fn len(&self) -> usize {
        let size = self.arr.len();
        let b = self.aboundary();
        if b > 0 {
            if !self.arr_nil(size - 1) && self.nodes.is_empty() {
                return size;
            }
            if b < size && !self.arr_nil(b - 1) && self.arr_nil(b) {
                return b;
            }
            let found = self.update_aboundary(b);
            if found > 0 {
                return found;
            }
        }
        if size > 0 && self.arr_nil(size - 1) {
            // Khuong & Morin's branchless binary search.
            let mut base = 0usize;
            let mut rest = size;
            loop {
                let half = rest >> 1;
                if half == 0 {
                    break;
                }
                if !self.arr_nil(base + half) {
                    base += half;
                }
                rest -= half;
            }
            let b = base + usize::from(!self.arr_nil(base));
            self.maybe_set_aboundary(b);
            b
        } else {
            size
        }
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.iter().all(|n| n.val.is_nil()) && self.arr.iter().all(Slot::is_hole)
    }

    /// `next(t, k)` (`luaH_next`): the entry after `k` (`nil` starts), `Ok(None)` at the end,
    /// `Err` for a key that is not in the table.
    #[allow(clippy::result_unit_err)]
    pub fn next(&self, k: &Value) -> Result<Option<(Value, Value)>, ()> {
        let na = self.arr.len();
        let mut i = match k {
            Value::Nil => 0,
            k => match k {
                Value::Num(n) if int_key(*n).is_some_and(|i| i > 0 && i as usize <= na) => *n as usize,
                _ => {
                    if self.nodes.is_empty() {
                        return Err(());
                    }
                    let mut n = self.main_position(k);
                    loop {
                        if next_key_eq(&self.nodes[n].key, k) {
                            break na + n + 1;
                        }
                        if self.nodes[n].next == 0 {
                            return Err(());
                        }
                        n = (n as i64 + self.nodes[n].next as i64) as usize;
                    }
                }
            },
        };
        while i < na {
            if !self.arr[i].is_hole() {
                return Ok(Some((Value::Num((i + 1) as f64), self.arr[i].unpack())));
            }
            i += 1;
        }
        let mut n = i - na;
        while n < self.nodes.len() {
            let node = &self.nodes[n];
            if !node.val.is_nil() {
                return Ok(Some((node.key.clone(), node.val.clone())));
            }
            n += 1;
        }
        Ok(None)
    }

    /// Every entry, in `next` order (a snapshot; for natives that walk a table).
    pub fn entries(&self) -> Vec<(Value, Value)> {
        let mut out = Vec::with_capacity(self.arr.len() + self.nodes.len());
        for (i, s) in self.arr.iter().enumerate() {
            if !s.is_hole() {
                out.push((Value::Num((i + 1) as f64), s.unpack()));
            }
        }
        out.extend(self.nodes.iter().filter(|n| !n.val.is_nil()).map(|n| (n.key.clone(), n.val.clone())));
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

    /// Positions: the array slots, then the nodes.
    pub(crate) fn trace<V: Visitor<Obj>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            if let Some(m) = &self.meta {
                v.strong(m);
            }
        }
        let na = self.arr.len();
        let total = na + self.nodes.len();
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
            let node = &self.nodes[pos - na];
            if node.val.is_nil() {
                // A key without a value never keeps its object (upstream marks only live nodes).
                if let Some(g) = node.key.as_obj() {
                    v.weak(g);
                }
                continue;
            }
            if let Some(k) = node.key.as_obj() {
                if weak_k {
                    v.weak(k)
                } else {
                    v.strong(k)
                }
            }
            if let Some(val) = node.val.as_obj() {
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
        for node in self.nodes.iter_mut() {
            let dead_key = node.key.as_obj().is_some_and(|g| is_garbage(g));
            if !node.val.is_nil() {
                let val_dead = node.val.as_obj().is_some_and(|g| is_garbage(g));
                if (weak_k && dead_key) || (weak_v && val_dead) {
                    node.val = Value::Nil;
                }
            }
            if node.val.is_nil() && dead_key {
                // The chain stays linked; the key only remembers its identity (`LUA_TDEADKEY`).
                node.key = Value::LightUserdata(DEAD_KEY, node.key.identity());
            }
        }
    }

    pub(crate) fn clear_refs(&mut self) {
        let meta = self.meta.take();
        self.arr = Default::default();
        self.nodes = Vec::new();
        self.lsizenode = 0;
        self.lastfree.set(0);
        drop(meta);
    }
}

/// Where [`Table::new_key`] put a key.
enum Slot2 {
    Array(usize),
    Node(usize),
}
