//! Keys with a hash and an equality of their own. A table can hold two callables for all its keys, and an
//! object key answers the `Hash` and `KeyEq` roles of its class. Tables without either keep the default rules.
use super::*;
use super::access::text_positions;
use super::super::arith::mix;

/// The callables that hash and compare keys.
pub(super) struct Keying {
    hash: Value,
    equal: Value,
    /// The callables were given to a table and take no receiver.
    free: bool,
}

#[cfg(target_pointer_width = "64")]
enum Binding {
    Shared,
    Unchecked(u32),
    Inherited(u32),
}

/// A key that finds its entry in a [`Context::t_ready`] container without the rules of the language: an integer
/// or an object by its word, a text by its bytes.
#[cfg(target_pointer_width = "64")]
pub(in crate::managed::dynamic) struct Probe<'a> {
    key: &'a Value,
    tag: u32,
    bits: u64,
    hash: u64,
}

#[cfg(target_pointer_width = "64")]
impl<'a> Probe<'a> {
    /// `key` is an INT.
    #[inline(always)]
    pub(in crate::managed::dynamic) fn integer(key: &'a Value) -> Self {
        let bits = key.word().bits;
        Self { key, tag: abi::INT, bits, hash: mix(bits) }
    }

    #[inline(always)]
    fn finds(&self, stored: &Value) -> bool {
        stored.tag() == self.tag && (stored.word().bits == self.bits || self.tag == abi::TEXT && self.spells(stored))
    }

    fn spells(&self, stored: &Value) -> bool {
        stored.with_text(|a| self.key.with_text(|b| a.buffer == b.buffer)).flatten() == Some(true)
    }
}

/// Where tables had entries lately, by the words of the table and of the key. A position here is only the first one to
/// look at: whoever takes it compares the key there.
pub(in crate::managed::dynamic) struct Places([Cell<u32>; 1 << Places::BITS]);

impl Places {
    const BITS: u32 = abi::PLACE_BITS;

    #[inline(always)]
    fn of(&self, on: &Value, key: u64) -> Place<'_> {
        let word = (on.word().bits ^ key).wrapping_mul(abi::KEY_FACTOR);
        let at = (word >> (u64::BITS - Self::BITS)) as usize;
        Place([&self.0[at], &self.0[at ^ 1]])
    }

    /// See [`abi::CallStack::places`].
    pub(in crate::managed::dynamic) fn address(&self) -> u64 { self.0.as_ptr() as usize as u64 }
}

/// Where the position of an entry is, that of the last one first. Other entries share both.
struct Place<'a>([&'a Cell<u32>; 2]);

impl Place<'_> {
    #[inline(always)]
    fn find<T>(&self, look: impl Fn(usize) -> Option<T>) -> Option<T> {
        self.0.iter().find_map(|at| look(at.get() as usize))
    }

    fn set(&self, position: usize) {
        let [first, second] = self.0;
        if first.get() as usize == position { return; }
        second.set(first.replace(position as u32));
    }
}

impl Default for Places {
    fn default() -> Self { Self([const { Cell::new(0) }; 1 << Self::BITS]) }
}

/// The hashes of some names. Most others are told apart by a bit.
pub(in crate::managed::dynamic) struct NameSet { bits: [u64; 64], hashes: Box<[u64]> }

impl NameSet {
    fn new(mut hashes: Vec<u64>) -> Self {
        hashes.sort_unstable();
        hashes.dedup();
        let mut bits = [0; 64];
        for hash in &hashes { bits[Self::word(*hash)] |= 1 << (hash % 64); }
        Self { bits, hashes: hashes.into_boxed_slice() }
    }

    #[inline(always)]
    fn word(hash: u64) -> usize { (hash >> 6) as usize % 64 }

    #[inline(always)]
    fn has(&self, hash: u64) -> bool {
        self.bits[Self::word(hash)] & 1 << (hash % 64) != 0 && self.hashes.binary_search(&hash).is_ok()
    }
}

/// Where enumeration shows the field a text names.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Shown {
    /// Before all others, in the order of these numbers: the name spells one.
    Number(u32),
    InOrder,
    /// Nowhere: a symbol or a name the program cannot spell.
    Never,
}

/// None for a key that is no text, and for one without memory to look at it.
pub(super) fn shown(key: &Value) -> Option<Shown> {
    let named = |name: &[u8]| match cursor::index_of(name) {
        Some(n) => Shown::Number(n),
        None if name.first() == Some(&0) => Shown::Never,
        None => Shown::InOrder,
    };
    match Short::of(key.word()) {
        Some(short) => Some(named(short.bytes())),
        None => key.with_text(|t| if t.symbol { Some(Shown::Never) } else { t.buffer.try_flatten().then(|| named(t.bytes())) })?,
    }
}

/// The number that a text spells the way enumeration counts positions, with no other digit or sign.
pub(in crate::managed::dynamic) fn counted(text: &Value) -> Option<u32> {
    if !text.is_text() { return None; }
    match shown(text) { Some(Shown::Number(n)) => Some(n), _ => None }
}

/// Whether a key is a text that is no symbol, hidden name or name of a position.
pub(in crate::managed::dynamic) fn ordinary_name(key: &Value) -> bool { shown(key) == Some(Shown::InOrder) }

/// Whether a key is such a text or a symbol.
pub(super) fn plain_name(key: &Value) -> bool { ordinary_name(key) || super::super::text::is_symbol(key) }

impl Shape {
    /// Only the names are immutable. Each object still has to have all its slots set.
    pub(super) fn ordinary_names(&self) -> bool {
        self.spreads.get().unwrap_or_else(|| {
            let ordinary = self.names.iter().all(ordinary_name);
            self.spreads.set(Some(ordinary));
            ordinary
        })
    }
}

/// The decimal digits of an integer of less than 20 of them.
fn spelled(index: i64, digits: &mut [u8; 20]) -> &[u8] {
    let (mut left, mut from) = (index.unsigned_abs(), digits.len());
    loop {
        from -= 1;
        digits[from] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 || from == 0 { break; }
    }
    if index < 0 && from > 0 {
        from -= 1;
        digits[from] = b'-';
    }
    &digits[from..]
}

impl Table {
    /// Every key stored under `hash`. False when memory ran out.
    pub(super) fn keys_with_hash(&self, hash: u64, out: &mut Vec<Value>) -> bool {
        let mut room = true;
        self.map.find(hash, |k| {
            if out.try_reserve(1).is_ok() { out.push(k.clone()); } else { room = false; }
            false
        });
        room
    }

    /// Replace the plain value of the entry at `pos`, which [`Table::find`] just gave. None, with
    /// nothing changed, when that holds an accessor or declares what it holds.
    fn replace_found(&mut self, pos: usize, value: &Value) -> Option<Value> {
        let fixed = self.count();
        if pos < fixed {
            if self.declared_at(pos).is_some() { return None; }
            return self.fixed.as_mut().map(|f| core::mem::replace(&mut f.slots[pos], value.clone()));
        }
        match self.map.val_mut(pos - fixed)? {
            Prop::Plain(v) => Some(core::mem::replace(v, value.clone())),
            Prop::Getset(_) | Prop::Locked(..) => None,
        }
    }

    /// Run `edit`, which adds or removes hashed entries alone, and keep what compiled code sees of the
    /// table right. The token of the receiver stays, so `edit` leaves the names it stands for alone.
    fn edit_entries<T>(&mut self, edit: impl FnOnce(&mut Self) -> T) -> T {
        let was_empty = self.map.is_empty();
        let out = edit(self);
        if self.map.is_empty() != was_empty { self.expose_entries(); }
        out
    }

    /// Of the hashed entries, compiled code only sees whether there are any, which changed.
    #[inline]
    fn expose_entries(&mut self) {
        if !self.separate || self.counted { return self.expose_kept(); }
        if self.direct.shape & 1 != 0 { self.direct.shape = abi::library_shape(self.kind, self.map.is_empty(), self.frozen()); }
    }

    /// [`Table::expose`] with the token that the table has.
    #[inline(never)]
    fn expose_kept(&mut self) {
        let token = self.direct.own_native;
        self.expose();
        self.direct.own_native = token;
    }
}

impl Context {
    fn keying_enabled(&self) -> bool {
        self.state().module.hooks[Hook::Hash as usize] != abi::NONE
    }

    fn t_keying(&self, on: &Value, key: &Value) -> Option<Keying> {
        if let Some(own) = on.read_table(|t| t.keys.clone()) {
            if !own.is_nil() {
                return own.with_table(|k| match (k.items.first(), k.items.get(1)) {
                    (Some(hash), Some(equal)) => Some(Keying { hash: hash.clone(), equal: equal.clone(), free: true }),
                    _ => None,
                }).flatten();
            }
        }
        self.class_keying(key)
    }

    fn class_keying(&self, key: &Value) -> Option<Keying> {
        if key.tag() != abi::REF || !self.keying_enabled() || !key.table_kind().is_some_and(fielded) { return None; }
        let hash = self.hook(key, Hook::Hash)?;
        let equal = self.hook(key, Hook::KeyEq).unwrap_or(Value::NIL);
        Some(Keying { hash, equal, free: false })
    }

    fn keying_call(&self, k: &Keying, f: &Value, args: Vec<Value>) -> Res<Value> {
        if k.free { self.call_free(f, args) } else { self.call_value(f, args) }
    }

    fn keyed_hash(&self, k: &Keying, key: &Value) -> Res<u64> {
        let code = self.keying_call(k, &k.hash, vec![key.clone()])?;
        self.hash(&Value::int(self.to_int(&code)?))
    }

    fn keyed_equal(&self, k: &Keying, stored: &Value, probe: &Value) -> Res<bool> {
        if stored.same(probe) { return Ok(true); }
        if k.equal.is_nil() { return self.equal(stored, probe); }
        if !k.free && !stored.table_kind().is_some_and(fielded) { return Ok(false); }
        let result = self.keying_call(k, &k.equal, vec![stored.clone(), probe.clone()])?;
        self.truthy(&result)
    }

    /// The hash to look `key` up under in the hashed part of `on`, and the stored key it equals when
    /// keys are compared by callables.
    pub(super) fn t_hashing(&self, on: &Value, key: &Value) -> Res<(u64, Option<Value>)> {
        if !self.keying_enabled() { return Ok((self.hash(key)?, None)); }
        let Some(k) = self.t_keying(on, key) else { return Ok((self.hash(key)?, None)) };
        let hash = self.keyed_hash(&k, key)?;
        let mut stored = Vec::new();
        if on.with_table(|t| t.keys_with_hash(hash, &mut stored)) != Some(true) { return self.exhausted(); }
        for candidate in stored {
            if self.keyed_equal(&k, &candidate, key)? { return Ok((hash, Some(candidate))); }
        }
        Ok((hash, None))
    }

    fn t_identity_key(&self, key: &Value) -> bool {
        !self.keying_enabled() && matches!(key.table_kind(), Some(abi::OBJECT | abi::CLASS))
    }

    /// A positive raw map hit for a key hashed solely by identity. No
    /// conversion, array index, structural comparison or user hash can
    /// participate. A weak map also reads its current entry every time.
    /// The returned owner is acquired while the entry is still borrowed.
    pub(in crate::managed::dynamic) fn t_object_entry(&self, on: &Value, key: &Value) -> Option<Value> {
        self.t_read_identity(on, key, Value::clone)
    }

    pub(in crate::managed::dynamic) fn t_read_identity<T>(
        &self, on: &Value, key: &Value, read: impl FnOnce(&Value) -> T,
    ) -> Option<T> {
        if key.tag() != abi::REF || !self.t_identity_key(key) { return None; }
        let hash = mix(key.word().bits);
        on.read_table(|t| {
            if t.kind != abi::MAP || !t.keys.is_nil() { return None; }
            let at = t.find(hash, |k| k.same(key))?;
            t.plain_entry_at(at, key).map(read)
        })?
    }

    /// Whether the object `key`, which is of no class, is known by its identity alone.
    fn t_known_by_identity(&self, key: &Value) -> bool {
        let rules = self.rules();
        match key.table_kind() {
            Some(abi::LIST | abi::MAP | abi::SET) => !rules.has(Rules::FROZEN_KEYS) && !rules.has(Rules::STRUCTURAL_KEYS),
            Some(_) => false,
            None => key.payload().is_some_and(|p| match &p.borrow().kind {
                Kind::Dynamic(Object::Function(_)) => true,
                #[cfg(feature = "aot-buffer")]
                Kind::Dynamic(Object::Typed(_)) => true,
                _ => false,
            }),
        }
    }

    /// Normalize before borrowing the table. An object can be its own
    /// key, so only numbers and texts may defer hashing until a slot misses.
    fn t_plain_key<T>(&self, key: &Value, f: impl FnOnce(&Value, Option<u64>) -> Option<T>) -> Option<T> {
        match key.tag() {
            abi::NUM | abi::INT => {
                let rules = self.rules();
                if let Some(i) = key.as_index().filter(|_| rules.has(Rules::NUMERIC_KEYS_UNIFY)) {
                    return f(&Value::int(i), None);
                }
                f(&access::number_key(rules, key), None)
            }
            abi::SHORT | abi::TEXT => f(key, None),
            abi::REF if self.t_identity_key(key) => f(key, Some(mix(key.word().bits))),
            abi::REF if !self.keying_enabled() && self.t_known_by_identity(key) => f(key, Some(self.hash(key).ok()?)),
            _ => None,
        }
    }

    #[inline]
    fn t_plain_hash(&self, key: &Value, prepared: Option<u64>) -> Option<u64> {
        prepared.or_else(|| match key.tag() {
            abi::INT => Some(mix(key.word().bits)),
            abi::TEXT | abi::SHORT if key.word().aux >> abi::TEXT_NAME_SHIFT == 0 => Some(self.text_hash(key)),
            _ => self.hash(key).ok(),
        })
    }

    /// Whether the hashed part of the map or set `t` holds every entry `key` can name, compared by the
    /// default rules.
    fn t_hashes_plainly(&self, t: &Table, key: &Value) -> bool {
        matches!(t.kind, abi::MAP | abi::SET) && t.keys.is_nil()
            && (!matches!(key.tag(), abi::NUM | abi::INT) || layout(t.kind, self.rules()) == Layout::Hashed)
    }

    /// Integer and identity keys compare by word, even on a collision.
    #[inline]
    fn t_near_entry<T>(
        &self, on: &Value, key: &Value, remember: bool, accepts: impl FnOnce(&Table) -> bool, read: impl FnOnce(Option<&Value>) -> T,
    ) -> Option<T> {
        let (tag, bits) = match key.tag() {
            abi::INT => (abi::INT, key.word().bits),
            abi::NUM if self.rules().has(Rules::NUMERIC_KEYS_UNIFY) => (abi::INT, key.as_index()? as u64),
            abi::REF if self.t_identity_key(key) => (abi::REF, key.word().bits),
            _ => return None,
        };
        on.read_table(|t| {
            if !accepts(t) || t.fixed.is_some() || !self.t_hashes_plainly(t, key) { return None; }
            let Some(map) = &t.map.0 else { return Some(read(None)) };
            let same = |k: &Value| k.tag() == tag && k.word().bits == bits;
            let entry = if map.is_indexed() {
                map.find_entry_at(mix(bits), same)
            } else {
                map.iter_pos().find(|(_, e)| same(&e.key))
            };
            match entry {
                Some((at, e)) => {
                    let Prop::Plain(v) = &e.val else { return None };
                    if remember { self.state().places.of(on, bits).set(at); }
                    Some(read(Some(v)))
                }
                None => Some(read(None)),
            }
        })?
    }

    /// What `read` makes of the own entry `key` of the map or set `on`, or of its absence, as
    /// [`Context::raw_get`] finds it. None when that has to decide.
    pub(in crate::managed::dynamic) fn t_quick_entry<T>(
        &self, on: &Value, key: &Value, read: impl FnOnce(Option<&Value>) -> T + Copy,
    ) -> Option<T> {
        self.t_near_entry(on, key, true, |_| true, read).or_else(|| self.t_full_entry(on, key, true, read))
    }

    /// Whether a [`Probe`] finds what the rules of the language find in a table of `kind` that nothing special is
    /// known of.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_keys_are_words(&self, kind: u32) -> bool {
        let rules = self.rules();
        rules.has(Rules::NUMERIC_KEYS_UNIFY) && !rules.has(Rules::BOOL_IS_INT) && !rules.has(Rules::NIL_REMOVES)
            && !self.keying_enabled() && layout(kind, rules) == Layout::Hashed
    }

    /// Whether `t` is a map or set of `kinds` whose entries alone tell what the methods of the library do. The
    /// token says that no entry, prototype or flag gives it a method or hook of its own.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    fn t_ready(state: &State, t: &Table, kinds: crate::kind::Kinds) -> bool {
        let own = t.direct.own_native;
        let shares = |set, kind| own == state.activations.ready(set) && kinds.has(kind);
        shares(false, abi::ON_MAP) || shares(true, abi::ON_SET)
    }

    /// `key` as [`Context::t_ready`] containers find it. An object can be its own key, so this comes before the
    /// table is borrowed.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(in crate::managed::dynamic) fn t_probe<'a>(&self, key: &'a Value) -> Option<Probe<'a>> {
        let bits = key.word().bits;
        let (tag, bits, hash) = match key.tag() {
            abi::INT => (abi::INT, bits, mix(bits)),
            abi::NUM => key.as_index().map(|i| (abi::INT, i as u64, mix(i as u64)))?,
            tag @ (abi::SHORT | abi::TEXT) => (tag, bits, self.text_hash(key)),
            abi::REF if self.t_identity_key(key) || self.t_known_by_identity(key) => (abi::REF, bits, mix(bits)),
            _ => return None,
        };
        Some(Probe { key, tag, bits, hash })
    }

    /// [`Context::t_library_entry`] of a [`Context::t_ready`] container.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(in crate::managed::dynamic) fn t_ready_entry<T>(
        &self, on: &Value, probe: Probe<'_>, kinds: crate::kind::Kinds, remember: bool, read: impl FnOnce(Option<&Value>) -> T,
    ) -> Option<T> {
        let state = self.dynamic.get()?;
        on.read_table(|t| {
            if !Self::t_ready(state, t, kinds) { return None; }
            match t.map.0.as_ref().and_then(|map| map.find_entry_at(probe.hash, |k| probe.finds(k))) {
                Some((at, e)) => {
                    let Prop::Plain(v) = &e.val else { return None };
                    if remember { state.places.of(on, probe.bits).set(at); }
                    Some(read(Some(v)))
                }
                None => Some(read(None)),
            }
        })?
    }

    /// [`Context::t_checked_store`] into a [`Context::t_ready`] container.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(in crate::managed::dynamic) fn t_ready_store(&self, on: &Value, probe: Probe<'_>, value: &Value, kinds: crate::kind::Kinds) -> Option<Value> {
        if value.tag() == abi::HOLE { return None; }
        let state = self.dynamic.get()?;
        on.edit_made_table(|t| {
            if !Self::t_ready(state, t, kinds) || !t.replaceable() { return None; }
            let map = t.map.map();
            let place = state.places.of(on, probe.bits);
            // The key can be the container itself, which is borrowed here.
            let remember = matches!(probe.tag, abi::SHORT | abi::TEXT);
            let near = if remember { place.find(|at| map.get(at).filter(|e| probe.finds(&e.key)).map(|_| at)) } else { None };
            let found = match near {
                Some(at) => Ok(at),
                None => map.find_or_vacant(probe.hash, |k| probe.finds(k)),
            };
            let vacant = match found {
                Ok(at) => return match map.val_mut(at)? {
                    Prop::Plain(v) => {
                        if remember { place.set(at); }
                        Some(core::mem::replace(v, value.clone()))
                    }
                    Prop::Getset(_) | Prop::Locked(..) => None,
                },
                Err(vacant) => vacant,
            };
            // A name of the program or of the library changes more than the entries.
            if !t.separate && matches!(probe.tag, abi::TEXT | abi::SHORT)
                && (map.is_empty() && self.name_hint(probe.key).is_some() || self.t_names_library(probe.hash)) { return None; }
            if !map.try_reserve(1) { return None; }
            let stored = if probe.key.tag() == probe.tag { probe.key.clone() } else { Value::int(probe.bits as i64) };
            let first = map.is_empty();
            let at = map.insert_vacant(vacant, probe.hash, stored, Prop::Plain(value.clone()));
            if first { t.expose_entries(); }
            if remember { place.set(at); }
            Some(Value::NIL)
        })
    }

    /// [`Context::t_checked_remove`] from a [`Context::t_ready`] container.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(in crate::managed::dynamic) fn t_ready_remove(&self, on: &Value, probe: Probe<'_>, kinds: crate::kind::Kinds) -> Option<bool> {
        let state = self.dynamic.get()?;
        // The entry drops after the table was let go of.
        let entry = on.edit_made_table(|t| {
            if !Self::t_ready(state, t, kinds) || !t.replaceable() || t.flags & SEALED != 0 { return None; }
            let entry = t.map.find_remove(probe.hash, |k| probe.finds(k));
            if entry.is_some() && t.map.is_empty() { t.expose_entries(); }
            Some(entry)
        })?;
        Some(entry.is_some())
    }

    /// Check the method binding, any hook and the entry in one borrow.
    #[inline(never)]
    pub(in crate::managed::dynamic) fn t_library_entry<T>(
        &self, on: &Value, key: &Value, (kinds, id): (crate::kind::Kinds, Intrinsic), hook: Option<Hook>,
        read: impl FnOnce(Option<&Value>) -> T + Copy,
    ) -> Option<T> {
        #[cfg(target_pointer_width = "64")]
        {
            let accepts = |t: &Table| matches!(self.t_binding(t, kinds), Some(Binding::Shared))
                && hook.is_none_or(|h| self.t_known_unhooked(t, h));
            if let Some(found) = self.t_near_entry(on, key, hook.is_none(), accepts, read) { return Some(found); }
        }
        if !self.t_finds_library(on, kinds, id) { return None; }
        let found = self.t_near_entry(on, key, hook.is_none(), |_| true, read).or_else(|| self.t_full_entry(on, key, hook.is_none(), read))?;
        hook.is_none_or(|h| self.t_no_hook(on, h)).then_some(found)
    }

    #[inline(never)]
    fn t_full_entry<T>(&self, on: &Value, key: &Value, remember: bool, read: impl FnOnce(Option<&Value>) -> T) -> Option<T> {
        let me = on.handle()?;
        self.t_plain_key(key, |key, hash| on.read_table(|t| {
            if !self.t_hashes_plainly(t, key) { return None; }
            let hash = self.t_plain_hash(key, hash)?;
            match t.find(hash, |k| self.t_same(me, k, key)) {
                Some(at) => t.plain_value(at, None).map(|v| {
                    if remember { self.state().places.of(on, key.word().bits).set(at); }
                    read(Some(v))
                }),
                None => Some(read(None)),
            }
        })?)
    }

    #[cfg(target_pointer_width = "64")]
    #[inline]
    fn t_binding(&self, t: &Table, kinds: crate::kind::Kinds) -> Option<Binding> {
        let kind = match t.kind { abi::MAP => abi::ON_MAP, abi::SET => abi::ON_SET, _ => return None };
        if !kinds.has(kind) { return None; }
        if !t.proto.is_nil() {
            let bare = t.linear.is_empty() && t.keys.is_nil() && t.hidden.is_empty() && t.items.is_empty() && !t.scope && !t.opaque;
            return bare.then_some(Binding::Inherited(t.kind));
        }
        let token = self.state().library_tokens[usize::from(t.kind == abi::SET)].get();
        if token == 0 { return None; }
        match t.direct.own_native {
            0 => Some(Binding::Unchecked(token)),
            own if own == token => Some(Binding::Shared),
            _ => None,
        }
    }

    /// Whether `on` is a map or set of `kinds` that finds the method `id` of the library under all of its names,
    /// as `Context::library_version` proved and the table kept since.
    pub(in crate::managed::dynamic) fn t_finds_library(&self, on: &Value, kinds: crate::kind::Kinds, id: Intrinsic) -> bool {
        #[cfg(target_pointer_width = "64")]
        {
            match on.read_table(|t| self.t_binding(t, kinds)).flatten() {
                // One that inherits, as a weak one does, has no token that others of its kind have.
                Some(Binding::Inherited(kind)) => self.t_unnamed(on) && self.t_inherits_library(on, kind, id),
                // A new one that nobody looked a method up on, or one that changed as a whole.
                Some(Binding::Unchecked(token)) => self.t_library_token(on) == Some(token),
                Some(Binding::Shared) => true,
                None => false,
            }
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            let _ = (on, kinds, id);
            false
        }
    }

    fn t_known_unhooked(&self, t: &Table, hook: Hook) -> bool {
        self.state().module.hooks[hook as usize] == abi::NONE
            || t.proto.is_nil() && t.linear.is_empty()
                && (!self.rules().has(Rules::PROTOTYPE_FIELD) || t.absent.get() & (1u64 << hook as u32) != 0)
    }

    /// Whether nothing the map or set `on` holds or inherits answers `hook`.
    fn t_no_hook(&self, on: &Value, hook: Hook) -> bool {
        if self.state().module.hooks[hook as usize] == abi::NONE || self.t_only_elements(on) { return true; }
        on.read_table(|t| self.t_known_unhooked(t, hook)) == Some(true) || self.hook(on, hook).is_none()
    }

    /// [`Context::contains`] for a map or set. None when that has to decide.
    pub(in crate::managed::dynamic) fn t_quick_has(&self, on: &Value, key: &Value) -> Option<bool> {
        let has = |v: Option<&Value>| v.is_some();
        let found = self.t_near_entry(on, key, false, |_| true, has).or_else(|| self.t_full_entry(on, key, false, has))?;
        self.t_no_hook(on, Hook::Contains).then_some(found)
    }

    /// [`Context::set`] for a map or set, which gives the value it replaced for the caller to drop.
    /// None, with nothing changed, when that has to decide.
    pub(in crate::managed::dynamic) fn t_quick_set(&self, on: &Value, key: &Value, value: &Value) -> Option<Value> {
        if !matches!(on.table_kind(), Some(abi::MAP | abi::SET))
            || !self.t_no_hook(on, Hook::SetIndex) || !self.t_no_hook(on, Hook::SetMissing) { return None; }
        self.t_quick_store(on, key, value)
    }

    /// Validate a shared method under the edit's borrow. Only an unproved
    /// binding or hook can request a second borrow, before any edit.
    #[inline]
    fn t_checked_edit<T>(
        &self, on: &Value, method: Option<(crate::kind::Kinds, Intrinsic)>, edit: impl Fn(&mut Table) -> Option<T>,
    ) -> Option<T> {
        if let Some((kinds, id)) = method {
            let assignment = id == Intrinsic::MapSet;
            #[cfg(target_pointer_width = "64")]
            if let Some(done) = on.edit_table(|t| {
                if !matches!(self.t_binding(t, kinds), Some(Binding::Shared)) { return None; }
                if assignment && (!self.t_known_unhooked(t, Hook::SetIndex) || !self.t_known_unhooked(t, Hook::SetMissing)) { return None; }
                Some(edit(t))
            })? { return done; }
            if !self.t_finds_library(on, kinds, id) { return None; }
            if assignment && (!self.t_no_hook(on, Hook::SetIndex) || !self.t_no_hook(on, Hook::SetMissing)) { return None; }
        }
        on.edit_table(edit)?
    }

    /// [`Context::raw_set`] for a map or set, as [`Context::t_quick_set`].
    ///
    /// A new entry that is not named like a method of the library or a hook changes no lookup of
    /// one, so the token that call sites know the receiver by stays (see `Context::library_version`),
    /// as does what was found about its hooks. A watched table is left to the general store.
    pub(in crate::managed::dynamic) fn t_quick_store(&self, on: &Value, key: &Value, value: &Value) -> Option<Value> {
        self.t_checked_store(on, key, value, None)
    }

    #[inline(never)]
    pub(in crate::managed::dynamic) fn t_checked_store(
        &self, on: &Value, key: &Value, value: &Value, method: Option<(crate::kind::Kinds, Intrinsic)>,
    ) -> Option<Value> {
        let removes = self.rules().has(Rules::NIL_REMOVES);
        if value.tag() == abi::HOLE || removes && (value.is_nil() || key.as_num().is_some_and(f64::is_nan)) { return None; }
        let me = on.handle()?;
        self.t_plain_key(key, |key, hash| self.t_checked_edit(on, method, |t| {
            if !self.t_hashes_plainly(t, key) || !t.replaceable() || t.scope { return None; }
            if t.kind == abi::MAP {
                let near = self.state().places.of(on, key.word().bits).find(|at| t.plain_value(at, Some(key)).map(|_| at));
                if let Some(at) = near { return t.replace_found(at, value); }
            }
            let hash = self.t_plain_hash(key, hash)?;
            let same = |k: &Value| self.t_same(me, k, key);
            if t.fixed.is_some() {
                let at = t.find(hash, same)?;
                return t.replace_found(at, value);
            }
            self.t_store_hashed(t, me, key, hash, value)
        }))
    }

    /// Store the entry `key` in the hashed part of `t`, whose handle is `me`: the value it replaced.
    fn t_store_hashed(&self, t: &mut Table, me: Handle, key: &Value, hash: u64, value: &Value) -> Option<Value> {
        // A map of few names of the program grows its fields along a shape.
        let grows = !t.separate && t.map.is_empty() && t.kind == abi::MAP && self.name_hint(key).is_some();
        if grows { return None; }
        let vacant = match t.map.map().find_or_vacant(hash, |k: &Value| self.t_same(me, k, key)) {
            Ok(at) => return t.replace_found(at, value),
            Err(vacant) => vacant,
        };
        if !t.map.try_reserve(1) { return None; }
        let named = !t.separate && matches!(key.tag(), abi::TEXT | abi::SHORT) && self.t_names_library(hash);
        t.edit_entries(|t| t.map.map().insert_vacant(vacant, hash, key.clone(), Prop::Plain(value.clone())));
        if named {
            t.unnamed = false;
            t.absent.set(0);
            t.direct.own_native = 0;
        }
        Some(Value::NIL)
    }

    /// A map or set with the entries of `source`, which is one of the same kind whose entries are no fields of it. None
    /// when they have to be stored one after the other.
    pub(in crate::managed::dynamic) fn t_copy_entries(&self, source: &Value) -> Option<Res<Value>> {
        let kind = source.read_table(|t| (t.separate && t.keys.is_nil() && t.weak == 0 && t.plain_entries().is_some()).then_some(t.kind)).flatten()?;
        let map = source.read_table(|t| match &t.map.0 {
            Some(map) => map.try_copy().map(|map| Entries(Some(alloc::boxed::Box::new(map)))),
            None => Some(Entries::default()),
        }).flatten()?;
        Some(self.new_collection(kind).inspect(|copy| {
            copy.edit_table(|t| t.edit_entries(|t| t.map = map));
        }))
    }

    /// Store entries in the new map or set `on`, up to the first one that [`Context::t_quick_store`] declines: how many
    /// that are. `on` may not be among them.
    pub(in crate::managed::dynamic) fn t_store_all<V: core::borrow::Borrow<Value>>(&self, on: &Value, entries: impl Iterator<Item = (V, V)>) -> usize {
        /// More room than this is only made for entries that are there: many of them can be the same.
        const ROOM: usize = 16;
        let Some(me) = on.handle() else { return 0 };
        let removes = self.rules().has(Rules::NIL_REMOVES);
        on.edit_table(|t| {
            if t.fixed.is_some() || !t.replaceable() || t.scope || !t.map.try_reserve(entries.size_hint().1.unwrap_or(0).min(ROOM)) { return 0; }
            let mut stored = 0;
            for (key, value) in entries {
                let (key, value): (&Value, &Value) = (key.borrow(), value.borrow());
                if value.tag() == abi::HOLE || removes && (value.is_nil() || key.as_num().is_some_and(f64::is_nan)) { break; }
                let old = self.t_plain_key(key, |key, hash| {
                    if !self.t_hashes_plainly(t, key) { return None; }
                    let hash = self.t_plain_hash(key, hash)?;
                    self.t_store_hashed(t, me, key, hash, value)
                });
                if old.is_none() { break; }
                stored += 1;
            }
            stored
        }).unwrap_or(0)
    }

    /// Remove the entry `key` of a map or set as [`Context::remove`] does: whether there was one.
    /// None, with nothing changed, when that has to decide.
    pub(in crate::managed::dynamic) fn t_quick_remove(&self, on: &Value, key: &Value) -> Option<bool> {
        self.t_checked_remove(on, key, None)
    }

    #[inline(never)]
    pub(in crate::managed::dynamic) fn t_checked_remove(
        &self, on: &Value, key: &Value, kinds: Option<crate::kind::Kinds>,
    ) -> Option<bool> {
        let me = on.handle()?;
        let method = kinds.map(|k| (k, Intrinsic::MapDelete));
        // The entry drops after the table was let go of.
        let entry = self.t_plain_key(key, |key, hash| self.t_checked_edit(on, method, |t| {
            if !self.t_hashes_plainly(t, key) || !t.replaceable() || t.flags & SEALED != 0 || t.scope || t.fixed.is_some() { return None; }
            let hash = self.t_plain_hash(key, hash)?;
            Some(t.edit_entries(|t| t.take(hash, |k| self.t_same(me, k, key))))
        }))?;
        Some(entry.is_some())
    }

    /// Remove all entries of a map or set, as removing one after the other does. False, with nothing changed, when
    /// that has to be done.
    pub(in crate::managed::dynamic) fn t_quick_clear(&self, on: &Value) -> bool {
        if !matches!(on.table_kind(), Some(abi::MAP | abi::SET))
            || !self.t_no_hook(on, Hook::Iterate) || !self.t_no_hook(on, Hook::DeleteIndex) { return false; }
        // The entries drop after the table was let go of. A cursor goes on with what is added later.
        let old = on.edit_table(|t| {
            let open = t.keys.is_nil() && t.replaceable() && t.flags & SEALED == 0 && !t.scope && t.fixed.is_none()
                && t.items.is_empty() && t.hidden.is_empty();
            open.then(|| t.edit_entries(|t| t.map.take_all()))
        }).flatten();
        old.is_some()
    }

    fn library_names(&self) -> impl Iterator<Item = u32> + '_ {
        let module = &self.state().module;
        let methods = module.methods.iter()
            .filter(|m| matches!(m.0, abi::ON_MAP | abi::ON_SET | abi::ON_FROZEN_SET | abi::ON_OBJECT)).map(|m| m.1);
        methods.chain(module.hooks.iter().copied().filter(|&name| name != abi::NONE))
    }

    fn name_hash(&self, name: u32) -> Option<u64> { self.state().module.hints.get(name as usize).map(|h| h.hash) }

    /// Whether a name of this hash may be the one of a hook that reads, writes, finds or removes entries.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_names_entry_hook(&self, hash: u64) -> bool {
        const HOOKS: [Hook; 7] = [
            Hook::GetIndex, Hook::GetMissing, Hook::SetIndex, Hook::SetMissing, Hook::DeleteIndex, Hook::Contains, Hook::Protect,
        ];
        HOOKS.iter().map(|&hook| self.state().module.hooks[hook as usize])
            .any(|name| name != abi::NONE && self.name_hash(name) == Some(hash))
    }

    /// The methods of the library for values of `kind` that a name of this hash may be the one of.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_methods_named(&self, kind: u8, hash: u64) -> impl Iterator<Item = Intrinsic> + '_ {
        self.state().module.methods.iter().filter(move |m| m.0 == kind && self.name_hash(m.1) == Some(hash)).filter_map(|m| Intrinsic::from_id(m.2))
    }

    /// Whether a name of this hash may be one the library gives containers or objects, or a hook.
    pub(super) fn t_names_library(&self, hash: u64) -> bool {
        self.state().library_names.get_or_init(|| NameSet::new(self.library_names().filter_map(|c| self.name_hash(c)).collect())).has(hash)
    }

    /// Whether no entry of `on` is named like a method of the library. A look at the keys tells, and
    /// [`Context::t_quick_store`] keeps it. For a large table that others fill, too, there is only a look each time
    /// that it is twice as large.
    #[cfg(target_pointer_width = "64")]
    pub(super) fn t_unnamed(&self, on: &Value) -> bool {
        const LOOKS: usize = 32;
        let clear = |k: &Value| !k.is_text() || self.hash(k).is_ok_and(|h| !self.t_names_library(h));
        let seen = on.read_table(|t| {
            if t.separate { return (t.properties.is_nil(), None); }
            if t.unnamed { return (true, None); }
            let slots = t.map.slots() + t.count();
            let looked = if slots <= LOOKS { 0 } else { slots.ilog2() as u8 + 1 };
            if looked != 0 && looked <= t.looked { return (false, None); }
            (t.every_key().all(clear), Some(looked))
        });
        let Some((none, looked)) = seen else { return false };
        if let Some(looked) = looked { on.edit_table(|t| (t.unnamed, t.looked) = (none, looked)); }
        none
    }

    /// The own fields that enumeration shows of the object `on`, in its order, when all of them are plain
    /// values: no accessor and no field made hidden.
    pub(in crate::managed::dynamic) fn t_plain_fields(&self, on: &Value) -> Option<Res<Vec<(Value, Value)>>> {
        self.t_project_fields(on, |k, v| (k.clone(), v.clone()))
    }

    /// Copy only what the caller needs from each plain field. The projection runs under the
    /// table borrow, so it must not allocate a managed value or call the program.
    pub(in crate::managed::dynamic) fn t_project_fields<T>(
        &self, on: &Value, pick: impl Fn(&Value, &Value) -> T,
    ) -> Option<Res<Vec<T>>> {
        let rules = self.rules();
        if !rules.has(Rules::TEXT_KEYS) || !rules.has(Rules::FIELDS_ARE_KEYS) { return None; }
        // Only a failed reservation retries, after read_table has released the
        // payload and before any calls to pick. Some(None) selects the general path.
        let project = |t: &Table| {
            if t.kind != abi::OBJECT || t.flags & BOXED != 0 || !t.hidden.is_empty() || t.weak != 0
                || !t.keys.is_nil() || !t.items.is_empty() { return Some(None); }
            let mut ordinary = true;
            if let Some(f) = &t.fixed {
                if !f.shape.grows() || f.slots.len() != f.shape.names.len() { return Some(None); }
                ordinary = f.shape.ordinary_names();
            }
            let count = t.count() + t.map.len();
            let (mut out, mut numbered) = (Vec::new(), Vec::new());
            out.try_reserve_exact(count).ok()?;
            let fixed = t.fixed.iter().flat_map(|f| f.shape.names.iter().zip(f.slots.iter())).map(|(name, v)| (name, Some(v), ordinary));
            let hashed = t.map.iter().map(|e| (&e.key, if let Prop::Plain(v) = &e.val { Some(v) } else { None }, false));
            for (name, v, ordinary) in fixed.chain(hashed) {
                let Some(v) = v.filter(|v| v.tag() != abi::HOLE) else { return Some(None) };
                match if ordinary { Some(Shown::InOrder) } else { shown(name) } {
                    Some(Shown::InOrder) => out.push(pick(name, v)),
                    Some(Shown::Number(n)) => {
                        if numbered.is_empty() { numbered.try_reserve_exact(count - out.len()).ok()?; }
                        numbered.push((n, pick(name, v)));
                    }
                    Some(Shown::Never) => {}
                    None => return Some(None),
                }
            }
            if numbered.is_empty() { return Some(Some(out)); }
            if !numbered.is_sorted_by_key(|e| e.0) { numbered.sort_unstable_by_key(|e| e.0); }
            let rest = out.len();
            out.try_reserve_exact(numbered.len()).ok()?;
            out.extend(numbered.into_iter().map(|e| e.1));
            out.rotate_left(rest);
            Some(Some(out))
        };
        self.try_storage(|| on.read_table(&project).unwrap_or(Some(None))).transpose()
    }

    /// Whether the text `key` names an own field of the object `t`, if anything of it.
    fn t_keys_fields(&self, t: &Table, key: &Value) -> bool {
        self.t_text_properties(Properties::Table(t), key)
    }

    fn t_text_properties(&self, t: Properties<'_>, key: &Value) -> bool {
        let rules = self.rules();
        t.object() && matches!(key.tag(), abi::TEXT | abi::SHORT)
            && rules.has(Rules::FIELDS_ARE_KEYS) && !rules.has(Rules::FIELD_ROLES)
            && !matches!(t, Properties::Table(t) if t.weak != 0)
    }

    /// Whether compiled code finds the fields of the object `t`, in which the text `key` names one, itself.
    fn t_keeps_entries(&self, t: &Table, key: &Value) -> bool {
        cfg!(target_pointer_width = "64") && t.fixed.is_none() && !t.map.is_empty() && t.replaceable() && !t.scope
            && self.t_keys_fields(t, key) && self.t_unhooked(t, Hook::GetIndex) && self.t_unhooked(t, Hook::SetIndex)
    }

    /// Whether the object `t`, which inherits from no other, has no `hook` of its own.
    pub(super) fn t_lacks_hook(&self, t: &Table, hook: Hook) -> bool {
        if self.state().module.hooks[hook as usize] == abi::NONE { return true; }
        if !(t.proto.is_nil() || t.proto.tag() == abi::NULL) || !t.linear.is_empty() { return false; }
        let bit = 1u64 << hook as u32;
        if !self.rules().has(Rules::PROTOTYPE_FIELD) || t.lacks() & bit != 0 { return true; }
        if t.find(self.hook_name(hook), |_| true).is_some() { return false; }
        t.note_lack(bit);
        true
    }

    /// Whether the object `on` with fields that no shape holds is known to have and inherit nothing under the constant
    /// `name`, and to be no function by a hook. Telling runs nothing.
    pub(in crate::managed::dynamic) fn t_ordinary_entries(&self, on: &Value, name: &Value) -> bool {
        let (Some(me), Some((_, hint))) = (on.handle(), self.name_hint(name)) else { return false };
        if self.t_names_library(hint.hash) { return false; }
        on.read_table(|t| {
            let same = |me, k: &Value| self.t_same(me, k, name);
            !t.map.is_empty() && t.weak == 0 && [Hook::GetMissing, Hook::GetIndex, Hook::Call].into_iter().all(|h| self.t_lacks_hook(t, h))
                && self.t_answers_nothing(t) && t.find(hint.hash, |k| same(me, k)).is_none() && self.t_none_added(t, hint.hash, same)
        }) == Some(true)
    }

    /// Whether the object `on` has an own field that the text `key` names. None when the general lookup must decide.
    pub(in crate::managed::dynamic) fn t_owns_text(&self, on: &Value, key: &Value) -> Option<bool> {
        if !matches!(key.tag(), abi::TEXT | abi::SHORT) { return None; }
        let me = on.handle()?;
        let place = self.state().places.of(on, key.word().bits);
        on.read_table(|t| {
            if !self.t_keys_fields(t, key) { return None; }
            let near = place.find(|at| t.plain_value(at, Some(key)));
            if near.is_some_and(|v| v.tag() != abi::HOLE) { return Some(true); }
            let at = t.find(self.text_hash(key), |k| self.t_same(me, k, key));
            if let Some(at) = at { place.set(at); }
            Some(at.is_some())
        })?
    }

    /// Whether `on` has something under `key` or, unless it has to be its `own`, inherits something. None when the
    /// general lookup must decide.
    pub(in crate::managed::dynamic) fn t_quickly_has(&self, on: &Value, key: &Value, own: bool) -> Option<bool> {
        match key.tag() {
            abi::TEXT | abi::SHORT if own => self.t_owns_text(on, key),
            abi::TEXT | abi::SHORT => self.t_reaches_text(on, key),
            abi::NUM | abi::INT | abi::INT32 => self.t_has_index(on, key.as_index()?, own),
            _ => None,
        }
    }

    /// Whether the text `key` names something that the object `on` has or inherits, where that is quickly told.
    fn t_reaches_text(&self, on: &Value, key: &Value) -> Option<bool> {
        let found = self.t_reached(on, key)?;
        self.t_keep_presence(on, key, found);
        Some(found)
    }

    fn t_reached(&self, on: &Value, key: &Value) -> Option<bool> {
        let me = on.handle()?;
        let place = self.state().places.of(on, key.word().bits);
        let found = on.read_table(|t| {
            if !self.t_keys_fields(t, key) || !self.t_lacks_hook(t, Hook::Contains) { return None; }
            if place.find(|at| t.plain_value(at, Some(key))).is_some_and(|v| v.tag() != abi::HOLE) { return Some(Some(true)); }
            let hash = self.text_hash(key);
            if let Some(at) = t.find(hash, |k| self.t_same(me, k, key)) {
                place.set(at);
                return Some(Some(true));
            }
            if !self.t_inherits_common(t) { return None; }
            if self.t_names_library(hash) { return Some(None); }
            self.t_none_added(t, hash, |me, k| self.t_same(me, k, key)).then_some(Some(false))
        })??;
        // The library has something under that name, though maybe not for objects.
        found.or_else(|| (self.steps_as_declared() && self.t_method_word(on, key).ok()?.is_some()).then_some(true))
    }

    /// [`Context::t_quickly_has`] for the name that the index `key` spells, which is a position in a list.
    fn t_has_index(&self, on: &Value, index: i64, own: bool) -> Option<bool> {
        let rules = self.rules();
        if !(0..i64::from(u32::MAX)).contains(&index) || !rules.has(Rules::TEXT_KEYS) || !rules.has(Rules::FIELDS_ARE_KEYS)
            || rules.has(Rules::FIELD_ROLES) || !own && !self.t_no_hook(on, Hook::Contains) { return None; }
        if on.table_kind() != Some(abi::LIST) { return self.t_has_number(on, index, own); }
        if !text_positions(abi::LIST, rules) { return None; }
        let held = crate::managed::dynamic::library::read_items(on, |items| items.get(index as usize).is_some_and(|v| v.tag() != abi::HOLE))?;
        if held { return Some(true); }
        let nothing = if own { self.t_only_elements(on) } else { self.t_item_absent(on, index) && self.t_no_item_added(index) };
        nothing.then_some(false)
    }

    /// [`Context::t_has_index`] of an object.
    fn t_has_number(&self, on: &Value, index: i64, own: bool) -> Option<bool> {
        if self.t_numberless(on) { return Some(false); }
        let mut digits = [0u8; 20];
        let name = spelled(index, &mut digits);
        let hash = mix(u64::from(crate::string::StrCore::hash_of(name)));
        let named = |k: &Value| k.spells(name);
        on.read_table(|t| {
            if t.kind != abi::OBJECT || t.flags & BOXED != 0 || !t.keys.is_nil() || t.weak != 0 || !t.items.is_empty() { return None; }
            if let Some(at) = t.find(hash, named) { return t.plain_value(at, None).is_none_or(|v| v.tag() != abi::HOLE).then_some(true); }
            if own { return Some(false); }
            if !self.t_inherits_common(t) || self.t_names_library(hash) || !self.t_none_added(t, hash, |_, k| named(k)) { return None; }
            if self.t_lacks_hook(t, Hook::GetMissing) && self.t_answers_nothing(t) { self.t_note_numberless(t); }
            Some(false)
        })?
    }

    /// Whether the object `t` inherits no more than all objects do.
    fn t_inherits_common(&self, t: &Table) -> bool {
        self.rules().has(Rules::PROTOTYPE_FIELD) && t.items.is_empty() && t.linear.is_empty() && (t.proto.is_nil() || t.proto.tag() == abi::NULL)
    }

    /// The names (1), values (0) or pairs of both (2) of the few own fields that enumeration shows of the object `on`,
    /// as a list. None when the general way must tell.
    pub(in crate::managed::dynamic) fn t_few_fields(&self, on: &Value, mode: u32) -> Option<Res<Value>> {
        let shape = self.t_listed(on)?;
        let count = shape.names.len();
        if count > abi::SHORT_LIST as usize { return None; }
        if mode == 1 { return Some(self.new_list_of(abi::LIST, shape.names.iter().cloned())); }
        let mut items = [const { Value::NIL }; abi::SHORT_LIST as usize];
        for (at, item) in items[..count].iter_mut().enumerate() { *item = self.t_listed_at(on, &shape, at)?; }
        if mode == 2 {
            for (item, name) in items.iter_mut().zip(&shape.names) {
                let pair = [name.clone(), core::mem::take(item)];
                *item = match self.new_list_of(abi::LIST, pair.into_iter()) {
                    Ok(pair) => pair,
                    Err(e) => return Some(Err(e)),
                };
            }
        }
        Some(self.new_list_of(abi::LIST, items.into_iter().take(count)))
    }

    /// Whether enumeration skips all that the object `on` inherits, as far as that is quickly told.
    fn t_shows_own(&self, on: &Value) -> bool {
        const MOST: usize = 8;
        let Some(mut next) = on.read_table(|t| t.proto.clone()) else { return false };
        for _ in 0..MOST {
            if next.tag() == abi::NULL { return true; }
            if next.is_nil() {
                let globals = &self.state().globals;
                return !self.rules().has(Rules::PROTOTYPE_FIELD) || self.t_nothing_added(globals, abi::ON_OBJECT)
                    || matches!(self.t_cached_extension(globals, abi::ON_OBJECT), Some((_, Some(added))) if added.read_table(Table::shows_nothing) == Some(true));
            }
            match next.read_table(|t| t.shows_nothing().then(|| t.proto.clone())) {
                Some(Some(proto)) => next = proto,
                _ => return false,
            }
        }
        false
    }

    /// The names that an enumeration of the object `on` gives, as a list that no one may change. None when the
    /// object has more to it than the fields of a shape.
    pub(in crate::managed::dynamic) fn t_enumerated(&self, on: &Value) -> Option<Res<Value>> {
        let shape = self.t_listed(on)?;
        if !self.t_shows_own(on) { return None; }
        if let Some(list) = shape.listed.get() { return Some(Ok(list.clone())); }
        let names = self.try_storage(|| {
            let mut names = Vec::new();
            names.try_reserve_exact(shape.names.len()).ok()?;
            names.extend(shape.names.iter().cloned());
            Some(names)
        });
        Some(names.and_then(|names| self.new_list(abi::LIST, names)).map(|list| {
            list.adjust_table(Table::freeze);
            shape.listed.get_or_init(|| list).clone()
        }))
    }

    /// The value of the own plain field that the text `key`, such as one made as the program runs, names, or NIL when
    /// neither the object nor anything it inherits from has it. None when the general lookup must decide.
    pub(super) fn t_text_field(&self, on: &Value, key: &Value) -> Option<Value> {
        if !matches!(key.tag(), abi::TEXT | abi::SHORT) { return None; }
        let me = on.handle()?;
        let place = self.state().places.of(on, key.word().bits);
        let mut untold = false;
        let value = on.read_properties(|t| {
            if !self.t_text_properties(t, key) || !self.t_unhooked_properties(t, Hook::GetIndex) { return None; }
            untold = matches!(t, Properties::Table(t) if t.direct.length != abi::KEYED_VIEW && self.t_keeps_entries(t, key));
            let near = place.find(|at| t.plain_value(at, Some(key)));
            if let Some(value) = near.filter(|v| v.tag() != abi::HOLE) { return Some(value.clone()); }
            let hash = self.text_hash(key);
            let Some(at) = t.find(hash, |k| self.t_same(me, k, key)) else {
                let nowhere = !self.t_names_library(hash) && !matches!(t, Properties::Table(t) if !t.items.is_empty())
                    && self.t_properties_answer_nothing(t) && self.t_no_added_property(t, hash, |me, k| self.t_same(me, k, key));
                return nowhere.then_some(Value::NIL);
            };
            let value = t.plain_value(at, None).filter(|v| v.tag() != abi::HOLE)?;
            place.set(at);
            Some(value.clone())
        })?;
        if untold { on.edit_table(|t| t.direct.length = abi::KEYED_VIEW); }
        value
    }

    /// The value that the object `on` has under the name that the index `key` spells, or NIL when neither it nor
    /// anything it inherits from has one. None when the general lookup must decide.
    pub(super) fn t_index_field(&self, on: &Value, key: &Value) -> Option<Value> {
        if !matches!(key.tag(), abi::NUM | abi::INT | abi::INT32) { return None; }
        self.t_read_index(on, key.as_index()?, |v| v.cloned().unwrap_or_default())
    }

    /// What `read` makes of that value, or of its absence.
    pub(in crate::managed::dynamic) fn t_read_index<T>(&self, on: &Value, index: i64, read: impl FnOnce(Option<&Value>) -> T) -> Option<T> {
        let rules = self.rules();
        if index >= 0 && self.t_numberless(on) { return Some(read(None)); }
        if !(0..1 << 53).contains(&index) || !rules.has(Rules::TEXT_KEYS)
            || !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::FIELD_ROLES) { return None; }
        let mut digits = [0u8; 20];
        let name = spelled(index, &mut digits);
        let hash = mix(u64::from(crate::string::StrCore::hash_of(name)));
        let named = |k: &Value| k.spells(name);
        on.read_table(|t| {
            if t.kind != abi::OBJECT || t.flags & BOXED != 0 || !t.keys.is_nil() || t.weak != 0 || !t.items.is_empty()
                || !self.t_unhooked(t, Hook::GetIndex) { return None; }
            match t.find(hash, named) {
                Some(at) => t.plain_value(at, None).filter(|v| v.tag() != abi::HOLE).map(|v| read(Some(v))),
                None if !self.t_names_library(hash) && self.t_answers_nothing(t) && self.t_none_added(t, hash, |_, k| named(k)) => {
                    self.t_note_numberless(t);
                    Some(read(None))
                }
                None => None,
            }
        })?
    }

    /// Whether [`Context::t_note_numberless`] found that the object `on` answers to no whole number.
    #[inline]
    fn t_numberless(&self, on: &Value) -> bool {
        let Some(payload) = on.payload().map(|p| p.borrow()) else { return false };
        let Kind::Dynamic(Object::Bare(bare)) = &payload.kind else { return false };
        bare.prototype().is_null() && bare::lasting(payload.shape).numberless.get() && self.state().numberless.get() == table::writes()
    }

    /// Keep for the shape of the object `t`, which answers to nothing but its names, that none of these is that of a
    /// whole number, and that all objects inherit no such name either.
    fn t_note_numberless(&self, t: &Table) {
        let spells_none = |bytes: &[u8]| bytes.first().is_some_and(|b| !b.is_ascii_digit());
        let other = |name: &Value| match Short::of(name.word()) {
            Some(short) => spells_none(short.bytes()),
            None => name.with_text(|t| t.symbol || t.buffer.try_flatten() && spells_none(t.bytes())) == Some(true),
        };
        let Some(fixed) = t.named_by() else { return };
        if !fixed.shape.names.iter().all(other) { return; }
        let state = self.state();
        let library = || self.library_names().all(|c| state.module.constants.get(c as usize).is_some_and(other));
        let writes = table::writes();
        if state.numberless.get() == writes || self.t_nothing_added(&state.globals, abi::ON_OBJECT) && library() {
            state.numberless.set(writes);
            fixed.shape.numberless.set(true);
        }
    }

    /// Whether the list `on`, which holds nothing at `index` counted from zero, gives NIL there: it has no names of its
    /// own, and nothing it inherits from answers. False when the general lookup must decide.
    pub(in crate::managed::dynamic) fn t_item_absent(&self, on: &Value, index: i64) -> bool {
        let rules = self.rules();
        let state = self.state();
        if rules.has(Rules::MISSING_THROWS) || !text_positions(abi::LIST, rules) || state.module.hooks[Hook::GetIndex as usize] != abi::NONE
            || state.module.hooks[Hook::Absent as usize] != abi::NONE { return false; }
        let plain = on.read_table(|t| {
            let shape = t.direct.shape;
            t.kind == abi::LIST && [false, true].iter().any(|&frozen| shape == abi::library_shape(abi::LIST, true, frozen))
                && usize::try_from(index).ok().and_then(|i| t.items.get(i)).is_none_or(|v| v.tag() == abi::HOLE)
        });
        if plain != Some(true) || !self.t_no_hook(on, Hook::GetMissing) { return false; }
        // Any other whole number is the name that it spells.
        if (0..i64::from(u32::MAX)).contains(&index) { return true; }
        index.unsigned_abs() < 1 << 53 && self.t_no_item_added(index)
    }

    /// Whether the program is known to have added nothing to all lists or all objects under the name that `index` spells.
    fn t_no_item_added(&self, index: i64) -> bool {
        let mut digits = [0u8; 20];
        let name = spelled(index, &mut digits);
        let hash = mix(u64::from(crate::string::StrCore::hash_of(name)));
        [abi::ON_LIST, abi::ON_OBJECT].into_iter().all(|kind| self.t_kind_lacks(kind, hash, |_, k| k.spells(name)))
    }

    /// Whether the text `key` with this hash, which names no field of the object `t` yet, becomes a hashed one with no
    /// more to it: nothing that `t` inherits from or that the library asks for answers to that name.
    fn t_takes_field(&self, t: &Table, key: &Value, hash: u64) -> bool {
        if t.awaited || t.fixed.is_some() || !(t.proto.is_nil() || t.proto.tag() == abi::NULL) || !t.linear.is_empty()
            || self.t_names_library(hash) || !self.t_lacks_hook(t, Hook::SetMissing) { return false; }
        if self.rules().has(Rules::PROTOTYPE_FIELD) && !self.t_none_added(t, hash, |me, k| self.t_same(me, k, key)) { return false; }
        // The first names of an object that the program knows lead it along shapes.
        !t.map.is_empty() || !self.has_name_for(key, hash)
    }

    /// The text that names the field of the object `on` that a whole number stands for, when it is a short one.
    pub(in crate::managed::dynamic) fn t_number_name(&self, on: &Value, key: &Value) -> Option<Value> {
        let rules = self.rules();
        let index = match key.tag() { abi::NUM | abi::INT | abi::INT32 => key.as_index()?, _ => return None };
        if !(0..10_000_000).contains(&index) || on.table_kind() != Some(abi::OBJECT) || !rules.has(Rules::TEXT_KEYS) { return None; }
        Value::short(rules.units(), spelled(index, &mut [0; 20]))
    }

    /// Remove the own plain field that the text `key` names of the object `on`. False, with nothing changed, when the
    /// general way must decide.
    pub(super) fn t_remove_text_field(&self, on: &Value, key: &Value) -> bool {
        if !matches!(key.tag(), abi::TEXT | abi::SHORT) { return false; }
        let Some(me) = on.handle() else { return false };
        let hook = Hook::DeleteIndex;
        if on.read_table(|t| self.t_lacks_hook(t, hook)) != Some(true) && self.hook(on, hook).is_some() { return false; }
        // The entry drops after the table was let go of.
        let entry = on.edit_table(|t| {
            if !self.t_keys_fields(t, key) || !t.replaceable() || t.flags & SEALED != 0 || t.scope || t.awaited { return None; }
            let hash = self.text_hash(key);
            let same = |k: &Value| self.t_same(me, k, key);
            t.find(hash, same).and_then(|at| t.plain_value(at, None)).filter(|v| v.tag() != abi::HOLE)?;
            t.direct.own_native = 0;
            if t.fixed.is_none() { return t.edit_entries(|t| t.take(hash, same)); }
            let entry = t.take(hash, same);
            t.expose();
            entry
        }).flatten();
        entry.is_some()
    }

    /// Replace the value of the own plain field that the text `key` names, in the slot of a shape where it was found
    /// lately. False, with nothing changed, when it is not there or when more than its value would change.
    pub(super) fn t_replace_near(&self, on: &Value, key: &Value, value: &Value) -> bool {
        if value.tag() == abi::HOLE || value.is_nil() && self.rules().has(Rules::NIL_REMOVES) { return false; }
        let place = self.state().places.of(on, key.word().bits);
        if self.t_stores_by_text(on) { return bare::replace(on, key, value, |is_it| place.find(is_it)).is_some(); }
        let old = on.edit_made_table(|t| {
            if t.direct.writes == 0 || !t.map.is_empty() || !self.t_keys_fields(t, key) || !self.t_unhooked(t, Hook::SetIndex) || t.scope { return None; }
            let slots = t.count();
            let at = place.find(|at| (at < slots && t.plain_value(at, Some(key)).is_some()).then_some(at))?;
            t.replace_found(at, value)
        });
        old.is_some()
    }

    /// Whether `on` is an object without a table, where a text names a field and nothing takes over a store by it.
    fn t_stores_by_text(&self, on: &Value) -> bool {
        let rules = self.rules();
        bare::seen(on).is_some() && rules.has(Rules::FIELDS_ARE_KEYS) && !rules.has(Rules::FIELD_ROLES)
            && self.state().module.hooks[Hook::SetIndex as usize] == abi::NONE
    }

    /// [`Context::t_set_text_field`] of an object that has its fields in the slots of a shape, or none yet, where `key`
    /// spells a name of the program.
    pub(super) fn t_set_shaped_field(&self, on: &Value, key: &Value, value: &Value) -> bool {
        if !matches!(key.tag(), abi::TEXT | abi::SHORT) || value.tag() == abi::HOLE { return false; }
        let before = if self.t_stores_by_text(on) { bare::seen(on).map_or(0, |seen| seen.0) } else {
            let shaped = on.read_table(|t| {
                t.map.is_empty() && self.t_keys_fields(t, key) && self.t_unhooked(t, Hook::SetIndex) && t.items.is_empty()
            });
            if shaped != Some(true) { return false; }
            self.t_shape_before(on)
        };
        let found = if self.name_hint(key).is_some() { None } else { self.name_of_text(key) };
        let name = match &found {
            Some(name) => name,
            None if key.word().aux >> abi::TEXT_NAME_SHIFT != 0 => key,
            None => return false,
        };
        if !matches!(self.t_put_known(on, name, value.clone()), Ok(Ok(()))) { return false; }
        if let Some((_, hint)) = self.name_hint(name) { self.state().places.of(on, key.word().bits).set(hint.field.get() as usize); }
        self.t_keep_put(on, name, before);
        true
    }

    /// Give the own plain field that the text `key` names the value, or the object a field with that name. False, with
    /// nothing changed, when the general store must decide.
    pub(super) fn t_set_text_field(&self, on: &Value, key: &Value, value: &Value) -> bool {
        if !matches!(key.tag(), abi::TEXT | abi::SHORT) { return false; }
        let Some(me) = on.handle() else { return false };
        if value.tag() == abi::HOLE || value.is_nil() && self.rules().has(Rules::NIL_REMOVES) { return false; }
        let place = self.state().places.of(on, key.word().bits);
        let old = on.edit_table(|t| {
            if !self.t_keys_fields(t, key) || !self.t_unhooked(t, Hook::SetIndex) || !t.replaceable() || t.scope { return None; }
            // What was kept of a table by its token is about its fields.
            t.direct.own_native = 0;
            if t.direct.length != abi::KEYED_VIEW && self.t_keeps_entries(t, key) { t.direct.length = abi::KEYED_VIEW; }
            let near = place.find(|at| t.plain_value(at, Some(key)).filter(|v| v.tag() != abi::HOLE).map(|_| at));
            if let Some(at) = near { return t.replace_found(at, value); }
            let hash = self.text_hash(key);
            if let Some(at) = t.find(hash, |k| self.t_same(me, k, key)) {
                t.plain_value(at, None).filter(|v| v.tag() != abi::HOLE)?;
                place.set(at);
                return t.replace_found(at, value);
            }
            if !self.t_takes_field(t, key, hash) || !t.map.try_reserve(1) { return None; }
            let at = t.edit_entries(|t| t.map.insert_new(hash, key.clone(), Prop::Plain(value.clone())));
            place.set(at);
            Some(Value::NIL)
        }).flatten();
        old.is_some()
    }

    /// The shape of the object `on`, when its names in order are all own fields enumeration shows of it, as
    /// [`Context::t_plain_fields`] gives them.
    pub(in crate::managed::dynamic) fn t_listed(&self, on: &Value) -> Option<Rc<Shape>> {
        let rules = self.rules();
        if !rules.has(Rules::TEXT_KEYS) || !rules.has(Rules::FIELDS_ARE_KEYS) { return None; }
        let payload = on.payload()?.borrow();
        let own;
        let (shape, fields): (&Held, &[Value]) = match &payload.kind {
            Kind::Dynamic(Object::Bare(b)) => { own = lasting(payload.shape); (&own, b.fields()) }
            Kind::Dynamic(Object::Table(t)) => {
                if t.kind != abi::OBJECT || t.flags & BOXED != 0 || !t.hidden.is_empty() || t.weak != 0
                    || !t.keys.is_nil() || !t.items.is_empty() || !t.map.is_empty() { return None; }
                let f = t.fixed.as_ref().filter(|f| f.shape.grows())?;
                (&f.shape, &f.slots)
            }
            _ => return None,
        };
        let all = fields.len() == shape.names.len() && fields.iter().all(|v| v.tag() != abi::HOLE) && shape.ordinary_names();
        all.then(|| shape.share())
    }

    /// Run `f` on the fields that `on` has now for the names of `shape`, a shape [`Context::t_listed`] gave, in their
    /// order. None when it has another one. `f` must not reach the program.
    pub(in crate::managed::dynamic) fn t_fields<T>(&self, on: &Value, shape: &Shape, f: impl FnOnce(&[Value]) -> T) -> Option<T> {
        let payload = on.payload()?.borrow();
        let address = core::ptr::from_ref(shape) as usize as u64;
        match &payload.kind {
            Kind::Dynamic(Object::Bare(b)) => (payload.shape == address).then(|| f(b.fields())),
            Kind::Dynamic(Object::Table(t)) => t.fixed.as_ref().filter(|f| f.shape.address() == address).map(|fixed| f(&fixed.slots)),
            _ => None,
        }
    }

    /// The value `on` has now for the name `at` of `shape`, a shape [`Context::t_listed`] gave. None when
    /// a lookup has to tell.
    pub(in crate::managed::dynamic) fn t_listed_at(&self, on: &Value, shape: &Rc<Shape>, at: usize) -> Option<Value> {
        self.t_fields(on, shape, |fields| fields.get(at).filter(|v| v.tag() != abi::HOLE).cloned())?
    }

    /// The hash of a value as a key: an object answers by the `Hash` role of its class.
    pub(in crate::managed::dynamic) fn key_hash(&self, v: &Value) -> Res<u64> {
        match self.class_keying(v) {
            Some(k) => self.keyed_hash(&k, v),
            None => self.hash(v),
        }
    }

    /// Whether two values are equal as keys: objects by the roles of their class, else as the default keys are.
    pub(in crate::managed::dynamic) fn key_equal(&self, a: &Value, b: &Value) -> Res<bool> {
        match self.class_keying(a) {
            Some(k) => self.keyed_equal(&k, a, b),
            None => Ok(self.identical(a, b)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A text for `s` that objects keep an entry for, except when it is a name of the program.
    fn entry_name(ctx: &Context, s: &str) -> Value {
        let text = ctx.new_text(s).unwrap();
        if ctx.program_name(&text, ctx.hash(&text).unwrap()).is_some() { return text; }
        ctx.new_text(&alloc::format!("{s} {}", "-".repeat(64))).unwrap()
    }

    #[test]
    fn a_new_collection_is_described_as_any_other() {
        use crate::managed::dynamic::image::tests::with_names;
        let text = |v: &Value| v.read_table(|t| alloc::format!("{:?} {}", t.direct, t.view)).unwrap();
        let again = |v: &Value| v.edit_table(|t| {
            let token = t.direct.own_native;
            t.expose();
            t.direct.own_native = token;
        }).unwrap();
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::COLLECTION_FIELDS).with(Rules::DOUBLE_NUMBERS), &["a", "size"], |ctx| {
            for kind in [abi::MAP, abi::SET] {
                let on = ctx.new_collection(kind).unwrap();
                let check = |step: &str| {
                    let now = text(&on);
                    again(&on);
                    assert_eq!(now, text(&on), "{step}");
                };
                check("new");
                for name in 0..2 { ctx.raw_set(&on, ctx.constant(name).clone(), Value::int(1)).unwrap(); }
                check("with entries");
                assert_eq!(ctx.length(&on).unwrap(), 2);
                for name in 0..2 { assert!(ctx.remove(&on, ctx.constant(name)).unwrap().is_some()); }
                check("empty again");
                ctx.set_field(&on, ctx.constant(0), Value::int(1)).unwrap();
                check("with a field");
                ctx.raw_set(&on, Value::int(3), Value::int(1)).unwrap();
                check("with a field and an entry");
            }
        });
    }
    use crate::managed::dynamic::image::tests::{with_methods, with_names};

    #[test]
    fn a_position_from_a_read_is_only_a_hint_for_the_next_store() {
        let rules = Rules::NUMERIC_KEYS_UNIFY.with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &[], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.new_text("a long name for a key").unwrap();
            let read = |key: &Value| ctx.t_quick_entry(&map, key, |v| v.and_then(Value::as_index)).unwrap();
            let set = |key: &Value, n| ctx.t_quick_store(&map, key, &Value::int(n)).unwrap();
            set(&Value::num(-0.0), 1);
            assert_eq!(read(&Value::num(0.0)), Some(1));
            assert_eq!(set(&Value::int(0), 2).as_index(), Some(1));
            for k in [&key, &Value::num(f64::NAN), &Value::num(1.25)] {
                set(k, 3);
                assert_eq!(read(k), Some(3));
                assert_eq!(set(k, 4).as_index(), Some(3));
                assert_eq!(read(k), Some(4));
                assert_eq!(ctx.t_quick_remove(&map, k), Some(true));
                assert!(set(k, 5).is_nil());
                assert_eq!(read(k), Some(5));
            }
            ctx.set(&object, key.clone(), Value::int(11)).unwrap();
            assert_eq!(ctx.t_text_field(&object, &key).unwrap().as_index(), Some(11));
            assert_eq!(set(&Value::num(1.25), 6).as_index(), Some(5));
            assert_eq!(read(&Value::int(0)), Some(2));
            ctx.t_accessors(&object, &key, Some(Value::NIL), None).unwrap();
            assert!(!ctx.t_set_text_field(&object, &key, &Value::int(7)));
        });
    }

    #[test]
    fn vacant_stores_keep_their_order_across_growth_and_leave_accessors_alone() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::FIELDS_ARE_KEYS);
        with_names(rules, &[], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            for n in 0..192 {
                assert!(ctx.t_set_entry(&map, &Value::int(n), &Value::int(n + 1)));
                assert_eq!(ctx.t_entry(&map, &Value::num(n as f64)).unwrap().as_index(), Some(n + 1));
            }
            for n in (0..192).step_by(2) {
                assert_eq!(ctx.t_quick_remove(&map, &Value::int(n)), Some(true));
                assert!(ctx.t_quick_store(&map, &Value::num(n as f64), &Value::int(n)).unwrap().is_nil());
            }
            let order = map.read_table(|t| t.map.iter().map(|e| e.key.as_index().unwrap()).collect::<Vec<_>>()).unwrap();
            assert_eq!(order, (1i64..192).step_by(2).chain((0..192).step_by(2)).collect::<Vec<_>>());
            let key = ctx.new_text("a computed property").unwrap();
            ctx.t_accessors(&map, &key, Some(Value::NIL), None).unwrap();
            assert!(!ctx.t_set_entry(&map, &key, &Value::int(99)));
            assert!(ctx.t_entry(&map, &key).is_none());
            assert!(ctx.has_own(&map, &key).unwrap());
        });
    }

    #[test]
    fn quick_entries_agree_with_the_general_operations() {
        let zero = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest);
        for rules in [zero, zero.with(Rules::NUMERIC_KEYS_UNIFY),
            zero.with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS)] {
            with_names(rules, &[], |ctx| {
                let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
                let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let owners = object.payload().unwrap().strong();
                let mut keys = vec![Value::num(1.0), Value::num(-0.0), Value::num(f64::NAN), Value::num(0.5), Value::num(1e300),
                    ctx.new_text("ab").unwrap(), ctx.new_text("a longer text").unwrap(), object.clone()];
                keys.extend((100..200).map(|i| Value::num(f64::from(i) + 0.25)));
                keys.extend((100..200).map(|i| Value::num(f64::from(i))));
                let shape = |on: &Value| on.read_table(|t| t.direct.shape).unwrap();
                let empty = shape(&map);
                for (i, key) in keys.iter().enumerate() {
                    assert_eq!(ctx.t_quick_entry(&map, key, |v| v.is_some()), Some(false));
                    assert!(ctx.t_quick_set(&map, key, &Value::int(-1)).is_some());
                    let old = ctx.t_quick_set(&map, key, &Value::int(i as i64)).unwrap();
                    assert_eq!(old.as_index(), Some(-1));
                    assert_eq!(ctx.raw_get(&map, key).unwrap().unwrap().as_index(), Some(i as i64));
                    assert_eq!(ctx.t_quick_has(&map, key), Some(true));
                }
                for (i, key) in keys.iter().enumerate() {
                    let found = ctx.t_quick_entry(&map, key, |v| v.and_then(Value::as_index));
                    assert_eq!(found, Some(Some(i as i64)));
                }
                assert_ne!(shape(&map), empty);
                assert_eq!(ctx.length(&map).unwrap(), keys.len());
                assert_eq!(ctx.t_quick_entry(&map, &Value::num(0.0), |v| v.and_then(Value::as_index)), Some(Some(1)));
                ctx.set(&map, Value::num(0.5), Value::int(77)).unwrap();
                assert_eq!(ctx.t_quick_entry(&map, &Value::num(0.5), |v| v.and_then(Value::as_index)), Some(Some(77)));
                // Conversions and other kinds of receivers belong to the general operations.
                let list = ctx.new_list(abi::LIST, Vec::new()).unwrap();
                assert_eq!(ctx.t_quick_entry(&map, &list, |v| v.is_some()), Some(false));
                assert!(ctx.t_quick_entry(&map, &Value::NIL, |_| ()).is_none());
                assert!(ctx.t_quick_entry(&list, &Value::num(0.0), |_| ()).is_none());
                assert!(ctx.t_quick_set(&object, &Value::num(0.0), &Value::NIL).is_none());
                for key in &keys {
                    assert_eq!(ctx.t_quick_remove(&map, key), Some(true));
                    assert_eq!(ctx.t_quick_entry(&map, key, |v| v.is_some()), Some(false));
                    assert_eq!(ctx.t_quick_remove(&map, key), Some(false));
                }
                assert_eq!(shape(&map), empty);
                drop(keys);
                assert_eq!(object.payload().unwrap().strong(), owners);
                map.with_table(|t| t.freeze());
                assert!(ctx.t_quick_set(&map, &Value::num(3.0), &Value::NIL).is_none());
                assert!(ctx.t_quick_remove(&map, &Value::num(3.0)).is_none());
            });
        }
    }

    #[test]
    fn a_prototype_rule_excludes_plain_map_access_even_before_a_prototype_is_set() {
        with_names(Rules::PROTOTYPE_FIELD, &["field"], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let key = ctx.new_text("field").unwrap();
            ctx.raw_set(&map, key.clone(), Value::int(17)).unwrap();
            assert!(ctx.t_entry(&map, &key).is_none());
            assert!(!ctx.t_set_entry(&map, &key, &Value::int(18)));
            assert!(!ctx.t_set_named_entry(&map, ctx.constant(0), &Value::int(19)));
            assert_eq!(ctx.raw_get(&map, &key).unwrap().unwrap().as_index(), Some(17));
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn an_edit_needs_a_receiver_that_finds_the_library() {
        use abi::Intrinsic as I;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY);
        with_names(rules, &[], |ctx| {
            let (map, set) = (ctx.new_table(Table::new(abi::MAP)).unwrap(), ctx.new_table(Table::new(abi::SET)).unwrap());
            let all = crate::kind::Kinds::of(&[abi::ON_MAP, abi::ON_SET]);
            let run = |on: &Value, id: I, kinds, key: f64| ctx.entry_edit(id as u32, kinds, on, &Value::num(key), &Value::num(key + 0.5));
            assert_eq!(run(&map, I::MapSet, all, 1.0), 0);
            for (on, at) in [(&map, 0), (&set, 1)] {
                ctx.state().library_tokens[at].set(7 + at as u32);
                on.edit_table(|t| t.direct.own_native = 7 + at as u32);
            }
            assert_eq!(run(&map, I::MapSet, all, 1.0), 1);
            assert_eq!(ctx.raw_get(&map, &Value::num(1.0)).unwrap().unwrap().as_num(), Some(1.5));
            assert_eq!([1.0, 2.0].map(|k| run(&map, I::MapHas, all, k)), [2, 1]);
            assert_eq!([1.0, 1.0].map(|k| run(&map, I::MapDelete, all, k)), [2, 1]);
            assert_eq!(run(&set, I::SetAdd, all, 3.0), 1);
            assert_eq!(run(&set, I::MapHas, all, 3.0), 2);
            // Classify and hash the receiver itself before borrowing it to edit.
            let own = |id: I| ctx.entry_edit(id as u32, all, &set, &set, &Value::NIL);
            assert_eq!(own(I::SetAdd), 1);
            assert_eq!(own(I::MapHas), 2);
            // A kind the name is not declared for, and a table with names of its own.
            assert_eq!(run(&set, I::MapHas, crate::kind::Kinds::of(&[abi::ON_MAP]), 3.0), 0);
            set.edit_table(|t| t.direct.own_native = 5);
            assert_eq!(run(&set, I::MapHas, all, 3.0), 0);
            assert_eq!(own(I::MapDelete), 0);
            assert_eq!(run(&set, I::SetAdd, all, 4.0), 0);
            // One without a token gets that of its kind, unless it cannot have it.
            set.edit_table(|t| t.direct.own_native = 0);
            assert_eq!(run(&set, I::MapHas, all, 3.0), 2);
            assert_eq!(set.read_table(|t| t.direct.own_native), Some(8));
            assert_eq!(own(I::MapDelete), 2);
            assert_eq!(own(I::MapHas), 1);
            assert_eq!(run(&set, I::MapHas, all, 4.0), 1);
            let closed = ctx.new_table(Table::new(abi::SET)).unwrap();
            closed.with_table(|t| t.freeze());
            assert_eq!(run(&closed, I::MapHas, all, 3.0), 0);
            assert_eq!(run(&set, I::MapClear, all, 0.0), 1);
            assert_eq!(run(&set, I::MapHas, all, 3.0), 1);
            assert_eq!(set.read_table(|t| t.direct.own_native), Some(8));
            assert_eq!(run(&Value::num(1.0), I::MapHas, all, 3.0), 0);
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn keys_that_are_words_find_the_entries_of_the_general_operations() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::FIELDS_ARE_KEYS);
        with_methods(rules, &["fetch", "field"], &[(abi::ON_MAP, 0, Intrinsic::MapGet as u32)], |ctx| {
            let kinds = crate::kind::Kinds::of(&[abi::ON_MAP, abi::ON_SET]);
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            ctx.t_library_token(&map).unwrap();
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = object.payload().unwrap().strong();
            let put = |on: &Value, k: &Value, n: i64| ctx.t_probe(k).and_then(|p| ctx.t_ready_store(on, p, &Value::int(n), kinds));
            let get = |on: &Value, k: &Value| ctx.t_probe(k).and_then(|p| ctx.t_ready_entry(on, p, kinds, true, |v| v.and_then(Value::as_index)));
            let take = |on: &Value, k: &Value| ctx.t_probe(k).and_then(|p| ctx.t_ready_remove(on, p, kinds));
            let general = |k: &Value| ctx.raw_get(&map, k).unwrap().and_then(|v| v.as_index());
            let keys = [Value::num(1.0), Value::int(-7), Value::num(-0.0), Value::num(9_007_199_254_740_991.0), Value::num(-3.0),
                ctx.new_text("ab").unwrap(), ctx.new_text("a longer text").unwrap(), ctx.new_text("").unwrap(), object.clone(), map.clone()];
            for (n, k) in keys.iter().enumerate() {
                let n = n as i64;
                assert_eq!(get(&map, k), Some(None));
                assert!(put(&map, k, n).unwrap().is_nil());
                assert_eq!((get(&map, k), general(k)), (Some(Some(n)), Some(n)));
                assert_eq!(put(&map, k, n + 100).unwrap().as_index(), Some(n));
                assert_eq!(ctx.t_quick_set(&map, k, &Value::int(n)).unwrap().as_index(), Some(n + 100));
            }
            // Another word for the same key.
            for (k, n) in [(Value::int(0), 2), (Value::num(0.0), 2), (Value::int(1), 0), (Value::num(-7.0), 1), (ctx.new_text("a longer text").unwrap(), 6)] {
                assert_eq!(get(&map, &k), Some(Some(n)));
            }
            // The first key written is kept, as the general operations keep it.
            assert_eq!(map.read_table(|t| t.map.iter().next().unwrap().key.tag()), Some(abi::INT));
            // Only the general operations compare these.
            for k in [Value::num(0.5), Value::num(f64::NAN), Value::NIL, Value::bool(true), Value::num(1e300)] {
                assert_eq!((get(&map, &k), take(&map, &k)), (None, None));
                assert!(put(&map, &k, 1).is_none());
            }
            // The name of a method takes the token away, which only the general operations do.
            let name = ctx.new_text("fetch").unwrap();
            assert!(put(&map, &name, 5).is_none());
            assert_eq!(get(&map, &keys[0]), Some(Some(0)));
            for k in &keys { assert_eq!((take(&map, k), take(&map, k), get(&map, k)), (Some(true), Some(false), Some(None))); }
            assert_eq!(ctx.length(&map).unwrap(), 0);
            // An empty table of its shape takes its first name from the general operations.
            assert!(put(&map, ctx.constant(1), 5).is_none());
            drop(keys);
            assert_eq!(object.payload().unwrap().strong(), owners);
            // A kind the name is not declared for, one without the token and one that cannot change.
            let one = Value::int(1);
            assert!(ctx.t_ready_store(&map, Probe::integer(&one), &one, crate::kind::Kinds::of(&[abi::ON_SET])).is_none());
            assert!(put(&ctx.new_table(Table::new(abi::MAP)).unwrap(), &one, 1).is_none());
            put(&map, &one, 1).unwrap();
            map.with_table(|t| t.freeze());
            assert_eq!((put(&map, &one, 2).is_none(), take(&map, &one), general(&one)), (true, None, Some(1)));
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn keys_with_rules_of_their_own_are_no_words() {
        let unified = Rules::DOUBLE_NUMBERS.with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::FIELDS_ARE_KEYS);
        for rules in [Rules::DOUBLE_NUMBERS, unified.with(Rules::BOOL_IS_INT), unified.with(Rules::NIL_REMOVES)] {
            with_methods(rules, &["fetch"], &[(abi::ON_MAP, 0, Intrinsic::MapGet as u32)], |ctx| {
                let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
                ctx.t_library_token(&map);
                assert_eq!(ctx.state().activations.ready(false), abi::NONE);
                assert!(ctx.t_ready_entry(&map, Probe::integer(&Value::int(1)), crate::kind::Kinds::of(&[abi::ON_MAP]), false, |_| ()).is_none());
            });
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn bound_reads_and_writes_recheck_methods_and_hooks() {
        use crate::managed::dynamic::image::tests::with_hooks;
        use Intrinsic as I;
        let rules = Rules::NUMERIC_KEYS_UNIFY.with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        let names = ["fetch", "contains", "assign", "missing"];
        let hooks = [(Hook::Contains, 1), (Hook::SetIndex, 2), (Hook::SetMissing, 3)];
        with_hooks(rules, &names, &[(abi::ON_MAP, 0, I::MapGet as u32)], &hooks, |ctx| {
            let kinds = crate::kind::Kinds::of(&[abi::ON_MAP]);
            let make = || {
                let on = ctx.new_table(Table::new(abi::MAP)).unwrap();
                ctx.t_library_token(&on).unwrap();
                on
            };
            let get = |on: &Value, k: &Value| ctx.t_library_entry(on, k, (kinds, I::MapGet), None, |v| v.and_then(Value::as_index));
            let edit = |on: &Value, id: I, k: &Value, n| ctx.entry_edit(id as u32, kinds, on, k, &Value::int(n));
            let map = make();
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let mut keys = vec![object, ctx.new_text("a text key").unwrap(), Value::num(2.5)];
            keys.extend((0..256).map(|i| Value::num(f64::from(i))));
            for (i, key) in keys.iter().enumerate() {
                assert_eq!(edit(&map, I::MapHas, key, 0), 1);
                assert_eq!(edit(&map, I::MapSet, key, i as i64), 1);
            }
            for (i, key) in keys.iter().enumerate() {
                assert_eq!(get(&map, key), Some(Some(i as i64)));
                assert_eq!(edit(&map, I::MapHas, key, 0), 2);
            }
            let key = Value::num(-0.0);
            for name in 0..names.len() {
                let on = make();
                assert_eq!(edit(&on, I::MapSet, &key, 7), 1);
                assert_eq!(edit(&on, I::MapHas, &key, 0), 2);
                assert_eq!(get(&on, &Value::int(0)), Some(Some(7)));
                ctx.raw_set(&on, ctx.constant(name as u32).clone(), Value::int(1)).unwrap();
                assert_eq!(get(&on, &key), None);
                assert_eq!(edit(&on, I::MapHas, &key, 0), 0);
                assert_eq!(edit(&on, I::MapSet, &key, 8), 0);
                assert_eq!(ctx.raw_get(&on, &key).unwrap().unwrap().as_index(), Some(7));
            }
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn a_map_that_inherits_finds_the_library_where_nothing_has_its_names() {
        use abi::Intrinsic as I;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::NUMERIC_KEYS_UNIFY).with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        let names = ["get", "%weak", "constructor"];
        let methods = [(abi::ON_MAP, 0, I::MapGet as u32)];
        crate::managed::dynamic::image::tests::with_hooks(rules, &names, &methods, &[(Hook::Weak, 1)], |ctx| {
            let table = |kind| ctx.new_table(Table::new(kind)).unwrap();
            let (map, proto, key) = (table(abi::MAP), table(abi::OBJECT), table(abi::OBJECT));
            ctx.raw_set(&proto, ctx.constant(1).clone(), ctx.new_text("k").unwrap()).unwrap();
            ctx.raw_set(&proto, ctx.constant(2).clone(), Value::int(1)).unwrap();
            ctx.t_set_prototype(&map, proto.clone()).unwrap();
            assert_ne!(map.read_table(|t| t.weak), Some(0));
            let on_map = crate::kind::Kinds::of(&[abi::ON_MAP]);
            assert!(ctx.t_finds_library(&map, on_map, Intrinsic::MapGet) && !ctx.t_finds_library(&map, crate::kind::Kinds::of(&[abi::ON_SET]), Intrinsic::MapHas));
            let list = ctx.new_list(abi::LIST, vec![]).unwrap();
            let function = ctx.new_function(0, 0, ExtrasBox::default()).unwrap();
            for (n, key) in [&key, &list, &function].into_iter().enumerate() {
                assert_eq!(ctx.entry_edit(I::MapSet as u32, on_map, &map, key, &Value::num(n as f64)), 1);
                assert_eq!(ctx.t_quick_entry(&map, key, |v| v.and_then(Value::as_num)), Some(Some(n as f64)));
                assert_eq!(ctx.raw_get(&map, key).unwrap().and_then(|v| v.as_num()), Some(n as f64));
            }
            // Another list is another key, and a key known by what it holds is none of these.
            let other = ctx.new_list(abi::LIST, vec![]).unwrap();
            assert_eq!(ctx.t_quick_entry(&map, &other, |v| v.is_some()), Some(false));
            assert_eq!(ctx.t_quick_entry(&map, &ctx.new_list(abi::TUPLE, vec![]).unwrap(), |v| v.is_some()), None);
            // The prototype gets a method of its own, which every map that inherits from it finds.
            ctx.raw_set(&proto, ctx.constant(0).clone(), function.clone()).unwrap();
            assert!(!ctx.t_finds_library(&map, on_map, Intrinsic::MapGet));
            ctx.remove(&proto, ctx.constant(0)).unwrap();
            assert!(ctx.t_finds_library(&map, on_map, Intrinsic::MapGet));
            ctx.raw_set(&map, ctx.constant(0).clone(), function).unwrap();
            assert!(!ctx.t_finds_library(&map, on_map, Intrinsic::MapGet));
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn inherited_entry_methods_ignore_only_unrelated_prototype_roles() {
        use crate::managed::dynamic::image::tests::with_hooks;
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        let names = ["fetch", "init", "weak", "contains"];
        let methods = [(abi::ON_MAP, 0, Intrinsic::MapGet as u32), (abi::ON_SET, 3, Intrinsic::MapHas as u32)];
        for (init, weak, contains, clear) in [(1, 2, 3, [true, true]), (0, 2, 3, [false, true]), (1, 3, 3, [false; 2]), (1, 2, 1, [false; 2])] {
            let hooks = [(Hook::Initialize, init), (Hook::Weak, weak), (Hook::Contains, contains)];
            with_hooks(rules, &names, &methods, &hooks, |ctx| {
                let table = |kind| ctx.new_table(Table::new(kind)).unwrap();
                let (parent, proto) = (table(abi::OBJECT), table(abi::OBJECT));
                ctx.t_set_prototype(&proto, parent.clone()).unwrap();
                ctx.raw_set(&proto, ctx.constant(init).clone(), Value::int(1)).unwrap();
                ctx.raw_set(&proto, ctx.constant(weak).clone(), ctx.new_text("k").unwrap()).unwrap();
                let kinds = [(abi::MAP, abi::ON_MAP, Intrinsic::MapGet), (abi::SET, abi::ON_SET, Intrinsic::MapHas)];
                for ((kind, receiver, id), clear) in kinds.into_iter().zip(clear) {
                    let on = table(kind);
                    ctx.t_set_prototype(&on, proto.clone()).unwrap();
                    let finds = || ctx.t_finds_library(&on, crate::kind::Kinds::of(&[receiver]), id);
                    assert_eq!(finds(), clear);
                    ctx.raw_set(&parent, ctx.constant(0).clone(), Value::int(2)).unwrap();
                    // A method of maps alone says nothing about sets.
                    assert_eq!(finds(), clear && kind == abi::SET);
                    ctx.remove(&parent, ctx.constant(0)).unwrap();
                    assert_eq!(finds(), clear);
                }
            });
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn a_large_map_is_looked_at_again_when_it_is_twice_as_large() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest);
        with_names(rules, &[], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let fill = |from: usize, to: usize| for n in from..to {
                ctx.raw_set(&map, ctx.new_text(&alloc::format!("the entry {n}")).unwrap(), Value::int(1)).unwrap();
            };
            let forget = || map.edit_table(|t| t.unnamed = false).unwrap();
            fill(0, 40);
            forget();
            assert!(ctx.t_unnamed(&map) && ctx.t_unnamed(&map));
            fill(40, 41);
            forget();
            assert!(!ctx.t_unnamed(&map));
            fill(41, 64);
            forget();
            assert!(ctx.t_unnamed(&map) && ctx.t_unnamed(&map));
            // An object as a key says nothing about names.
            ctx.raw_set(&map, map.clone(), Value::int(1)).unwrap();
            assert!(ctx.t_unnamed(&map));
        });
    }

    #[test]
    fn clearing_removes_everything_and_a_cursor_goes_on_behind_it() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest);
        with_names(rules, &[], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = object.payload().unwrap().strong();
            assert!(ctx.t_quick_clear(&map) || map.read_table(|t| t.map.is_empty()) == Some(true));
            for i in 0..40 { ctx.t_quick_set(&map, &Value::num(f64::from(i) + 0.5), &object).unwrap(); }
            let mut cursor = 0;
            for _ in 0..3 { assert!(map.read_table(|t| t.entry_at(&mut cursor)).unwrap().is_some()); }
            assert!(ctx.t_quick_clear(&map));
            assert_eq!(ctx.length(&map).unwrap(), 0);
            assert_eq!(object.payload().unwrap().strong(), owners);
            ctx.t_quick_set(&map, &Value::num(7.5), &Value::int(1)).unwrap();
            assert_eq!(map.read_table(|t| t.entry_at(&mut cursor)).unwrap().unwrap().0.as_num(), Some(7.5));
            assert!(map.read_table(|t| t.entry_at(&mut cursor)).unwrap().is_none());
            map.with_table(|t| t.freeze());
            assert!(!ctx.t_quick_clear(&map) && !ctx.t_quick_clear(&object));
            assert_eq!(ctx.length(&map).unwrap(), 1);
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn a_plain_list_has_nil_where_it_holds_nothing() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["name"], |ctx| {
            let list = ctx.new_list(abi::LIST, vec![Value::int(1), Value::HOLE]).unwrap();
            // The first general lookup learns that the program added nothing to lists.
            for i in [-1, 2, 5] { assert!(ctx.get(&list, &Value::num(i as f64)).unwrap().is_nil()); }
            assert!(!ctx.t_item_absent(&list, 0));
            assert!([1, 2, 5, i64::from(u32::MAX) - 1].iter().all(|&i| ctx.t_item_absent(&list, i)));
            assert!(!ctx.t_item_absent(&list, i64::MIN) && !ctx.t_item_absent(&list, 1 << 53));
            let all = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&all, ctx.new_text("-1").unwrap(), Value::int(7)).unwrap();
            ctx.raw_set(&ctx.state().globals, ctx.new_text("\0builtin9").unwrap(), all).unwrap();
            assert_eq!(ctx.get(&list, &Value::num(-1.0)).unwrap().as_index(), Some(7));
            assert!(!ctx.t_item_absent(&list, -1));
            ctx.raw_set(&list, ctx.constant(0).clone(), Value::int(2)).unwrap();
            assert!(!ctx.t_item_absent(&list, 5));
            assert!(!ctx.t_item_absent(&Value::int(1), 5));
        });
        with_names(rules.with(Rules::MISSING_THROWS), &[], |ctx| {
            assert!(!ctx.t_item_absent(&ctx.new_list(abi::LIST, vec![]).unwrap(), 0));
        });
    }

    #[test]
    fn integers_are_spelled_as_they_display() {
        for i in [0, 7, -1, 10, -120, 9_007_199_254_740_991, -9_007_199_254_740_991] {
            assert_eq!(spelled(i, &mut [0; 20]), alloc::format!("{i}").as_bytes());
        }
    }

    #[test]
    fn an_index_finds_the_field_that_it_spells() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &[], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for i in [0.0, 7.0, 1234567.0, 12345678.0, 9_007_199_254_740_991.0] {
                let key = Value::num(i);
                assert!(ctx.get(&object, &key).unwrap().is_nil());
                assert!(ctx.t_index_field(&object, &key).is_none_or(|v| v.is_nil()));
                ctx.set(&object, key.clone(), Value::int(3)).unwrap();
                assert_eq!(ctx.t_index_field(&object, &key).unwrap().as_index(), Some(3));
                assert_eq!(ctx.t_index_field(&object, &Value::int(i as i64)).unwrap().as_index(), Some(3));
            }
            assert_eq!(ctx.t_index_field(&object, &Value::num(-0.0)).unwrap().as_index(), Some(3));
            for other in [Value::num(-1.0), Value::num(0.5), Value::num(f64::NAN), Value::NIL] {
                assert!(ctx.t_index_field(&object, &other).is_none());
            }
            assert!(ctx.t_read_index(&object, 7, |v| v.and_then(Value::as_index)) == Some(Some(3)));
            assert!(ctx.t_read_index(&object, -7, |_| ()).is_none() && ctx.t_read_index(&object, 1 << 53, |_| ()).is_none());
            // What it inherits from may have the name.
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.t_set_prototype(&child, object.clone()).unwrap();
            assert!(ctx.t_index_field(&child, &Value::num(7.0)).is_none());
            assert_eq!(ctx.get(&child, &Value::num(7.0)).unwrap().as_index(), Some(3));
            let list = ctx.new_list(abi::LIST, vec![Value::int(1)]).unwrap();
            assert!(ctx.t_index_field(&list, &Value::num(7.0)).is_none());
        });
    }

    #[test]
    fn a_text_made_at_run_time_reaches_own_plain_fields_alone() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["longer name"], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = |s: &str| entry_name(ctx, s);
            for (name, added) in [("longer name", false), ("made up here", false), ("x1", true)] {
                assert!(ctx.t_text_field(&object, &key(name)).is_none_or(|v| v.is_nil()));
                assert_eq!(ctx.t_owns_text(&object, &key(name)), Some(false));
                assert_eq!(ctx.t_set_text_field(&object, &key(name), &Value::int(1)), added);
                if !added { ctx.set(&object, key(name), Value::int(2)).unwrap(); }
                assert_eq!(ctx.t_reaches_text(&object, &key(name)), Some(true));
                assert!(ctx.t_set_text_field(&object, &key(name), &Value::int(3)));
                assert_eq!(ctx.t_text_field(&object, &key(name)).unwrap().as_index(), Some(3));
                assert_eq!(ctx.get(&object, &key(name)).unwrap().as_index(), Some(3));
            }
            for other in [Value::num(1.0), Value::NIL] { assert!(ctx.t_text_field(&object, &other).is_none()); }
            object.with_table(|t| t.freeze());
            assert!(!ctx.t_set_text_field(&object, &key("x1"), &Value::int(4)));
            assert_eq!(ctx.t_text_field(&object, &key("x1")).unwrap().as_index(), Some(3));
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            ctx.raw_set(&map, key("x1"), Value::int(1)).unwrap();
            assert!(ctx.t_text_field(&map, &key("x1")).is_none());
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn compiled_code_reads_the_entries_of_objects_that_nothing_special_is_known_of() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &[], |ctx| {
            let key = |s: &str| entry_name(ctx, s);
            let shown = |on: &Value| on.read_table(|t| t.direct.length == abi::KEYED_VIEW) == Some(true);
            let make = || {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.set(&on, key("made up"), Value::int(1)).unwrap();
                on
            };
            for stores in [false, true] {
                let access = |on: &Value, name: &str| match stores {
                    true => ctx.t_set_text_field(on, &key(name), &Value::int(2)),
                    false => ctx.t_text_field(on, &key(name)).is_some(),
                };
                let on = make();
                assert!(!shown(&on) && access(&on, "made up") && shown(&on));
                ctx.set(&on, key("another"), Value::int(1)).unwrap();
                assert!(access(&on, "another") && shown(&on));
                ctx.t_accessors(&on, &key("x"), Some(Value::NIL), None).unwrap();
                assert!(access(&on, "made up") && shown(&on));
                on.with_table(|t| t.freeze());
                assert!(!shown(&on));
                let _ = access(&on, "made up");
                assert!(!shown(&on));
                let on = make();
                assert!(access(&on, "made up") && shown(&on));
                ctx.t_remove_own(&on, &key("made up")).unwrap();
                assert!(!shown(&on));
                let on = make();
                assert!(access(&on, "made up"));
                if on.with_table(|t| t.watch(None)).unwrap() { on.adjust_table(|_| ()); }
                assert!(!shown(&on) && access(&on, "made up") != stores && !shown(&on));
            }
            assert_eq!(ctx.state().activations.places(), ctx.state().places.address());
        });
    }

    #[test]
    fn an_absent_name_reads_as_nothing_where_nothing_else_answers_for_it() {
        use crate::managed::dynamic::image::tests::with_hooks;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_hooks(rules, &["on get", "shown"], &[(abi::ON_OBJECT, 1, Intrinsic::ToText as u32)], &[(Hook::GetMissing, 0)], |ctx| {
            let key = |s: &str| ctx.new_text(s).unwrap();
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.set(&on, key("made up"), Value::int(1)).unwrap();
            assert!(ctx.t_added_to(&on).unwrap().is_empty());
            // The first look for the hook is not a quick one.
            assert!(ctx.get(&on, &key("absent")).unwrap().is_nil());
            let read = |on: &Value, name: &str| ctx.t_text_field(on, &key(name)).map(|v| v.is_nil());
            assert_eq!((read(&on, "made up"), read(&on, "absent"), read(&on, "shown")), (Some(false), Some(true), None));
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.set(&child, key("own"), Value::int(1)).unwrap();
            ctx.t_set_prototype(&child, on.clone()).unwrap();
            assert_eq!((read(&child, "own"), read(&child, "made up"), read(&child, "absent")), (Some(false), None, None));
            ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(2)).unwrap();
            assert_eq!((read(&on, "made up"), read(&on, "absent")), (Some(false), None));
        });
    }

    #[test]
    fn a_position_has_two_places() {
        let places = Places::default();
        let on = Value::int(3);
        let other = (0..).find(|&k| k != 7 && std::ptr::eq(places.of(&on, k).0[0], places.of(&on, 7).0[0])).unwrap();
        let has = |key, at| places.of(&on, key).find(|p| (p == at).then_some(())).is_some();
        places.of(&on, 7).set(20);
        places.of(&on, other).set(30);
        assert!(has(7, 20) && has(other, 30) && !has(7, 40));
        places.of(&on, other).set(30);
        assert!(has(7, 20));
        places.of(&on, other).set(40);
        assert!(!has(7, 20) && has(7, 30));
    }

    #[test]
    fn a_field_is_only_added_quickly_where_nothing_else_answers_for_its_name() {
        use crate::managed::dynamic::image::tests::with_hooks;
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        let methods = [(abi::ON_OBJECT, 1, Intrinsic::ToText as u32)];
        with_hooks(rules, &["on set", "shown", "name"], &methods, &[(Hook::SetMissing, 0)], |ctx| {
            let make = || ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = |s: &str| entry_name(ctx, s);
            let add = |on: &Value, name: &str| ctx.t_set_text_field(on, &key(name), &Value::int(1));
            let on = make();
            assert!(!add(&on, "made up"));
            // The first look at what was added to all objects is not a quick one.
            assert!(ctx.t_added_to(&on).unwrap().is_empty());
            assert!(add(&on, "made up") && !add(&on, "shown"));
            // A name of the program would start a shape instead of the first entry.
            assert!(!add(&make(), "name") && add(&on, "name"));
            let answers = make();
            assert!(add(&answers, "made up"));
            ctx.raw_set(&answers, ctx.constant(0).clone(), Value::int(2)).unwrap();
            assert!(!add(&answers, "another") && add(&answers, "made up"));
            let child = make();
            ctx.t_set_prototype(&child, on.clone()).unwrap();
            assert!(!add(&child, "made up"));
            ctx.t_set_prototype(&child, Value::NULL).unwrap();
            assert!(add(&child, "made up"));
            let symbol = crate::managed::dynamic::text::to_symbol(ctx, &[key("made up")]).unwrap();
            assert!(ctx.t_set_text_field(&on, &symbol, &Value::int(7)));
            assert_eq!(ctx.raw_get(&on, &symbol).unwrap().unwrap().as_index(), Some(7));
            for refused in [Value::int(1), Value::NIL] { assert!(!ctx.t_set_text_field(&on, &refused, &Value::int(1))); }
        });
    }

    #[test]
    fn objects_of_one_shape_are_enumerated_by_one_list() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["a", "b"], |ctx| {
            let make = |count: u32| {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                for i in 0..count { ctx.raw_set(&on, ctx.constant(i).clone(), Value::int(i64::from(i) + 4)).unwrap(); }
                on
            };
            let (one, other, less) = (make(2), make(2), make(1));
            let shown = |v: Value| ctx.display(&v, false).unwrap();
            for (mode, names) in [(0, "4,5"), (1, "a,b"), (2, "a,4,b,5")] {
                let list = ctx.t_few_fields(&one, mode).unwrap().unwrap();
                let flat: Vec<_> = list.read_table(|t| t.items.to_vec()).unwrap().into_iter()
                    .flat_map(|v| v.read_table(|t| t.items.to_vec()).unwrap_or_else(|| vec![v.clone()])).map(shown).collect();
                assert_eq!(flat.join(","), names);
            }
            assert!(ctx.t_enumerated(&one).is_none());
            assert!(ctx.t_added_to(&one).unwrap().is_empty());
            let list = |on: &Value| ctx.t_enumerated(on).unwrap().unwrap();
            assert!(list(&one).same(&list(&other)) && !list(&one).same(&list(&less)));
            assert!(!list(&one).read_table(Table::replaceable).unwrap());
            ctx.raw_set(&other, entry_name(ctx, "made up"), Value::int(1)).unwrap();
            assert!(ctx.t_enumerated(&other).is_none() && ctx.t_few_fields(&other, 1).is_none());
            ctx.t_set_prototype(&less, one.clone()).unwrap();
            assert!(ctx.t_enumerated(&less).is_none());
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn additions_that_do_not_show_leave_the_list_of_names_alone() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["a", "b"], |ctx| {
            let make = |proto: &Value| {
                let on = ctx.new_object_with(abi::OBJECT, proto).unwrap();
                ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(4)).unwrap();
                on
            };
            let key = |s: &str| ctx.new_text(s).unwrap();
            let listed = |on: &Value| { let _ = ctx.t_enumerated(on); ctx.t_enumerated(on).is_some() };
            let ext = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&ctx.state().globals, key("\0builtin9"), ext.clone()).unwrap();
            let on = make(&Value::NIL);
            ctx.t_added_to(&on).unwrap();
            assert!(listed(&on));
            ctx.t_define(&ext, &key("quiet"), Value::int(1), false).unwrap();
            assert!(listed(&on));
            let class = ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap();
            ctx.t_define(&class, &key("method"), Value::int(1), false).unwrap();
            let heir = make(&class);
            assert!(listed(&heir));
            // A map keeps its fields apart.
            let map = ctx.new_table(Table { separate: true, ..Table::new(abi::MAP) }).unwrap();
            assert!(!listed(&make(&map)));
            ctx.t_define(&class, &key("shown"), Value::int(1), true).unwrap();
            assert!(!listed(&heir) && listed(&on));
            ctx.t_define(&ext, &key("shown"), Value::int(1), true).unwrap();
            assert!(!listed(&on));
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn a_store_under_a_name_of_the_program_leads_along_shapes_and_is_known_after() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["a", "b"], |ctx| {
            let make = || ctx.new_object_with(abi::OBJECT, &Value::NIL).unwrap();
            ctx.t_added_to(&make()).unwrap();
            let shape = |on: &Value| on.read_table(|t| t.fixed.as_ref().map(|f| f.shape.address())).flatten();
            let kept = |of: u64, name: u32, more: u64| {
                ctx.state().lookups.borrow().find(of, ctx.t_lookup_key(name) | more).map(|e| (e.kind, e.value.word().bits))
            };
            let (on, twin) = (make(), make());
            let before = ctx.t_shape_before(&on);
            // The same letters made at run time are the same name.
            assert!(ctx.t_set_shaped_field(&on, ctx.constant(0), &Value::int(1)));
            assert!(ctx.t_set_shaped_field(&twin, &ctx.new_text("a").unwrap(), &Value::int(2)));
            assert!(shape(&on).is_some() && shape(&on) == shape(&twin));
            assert_eq!(kept(before, 0, abi::Lookup::STORES), Some((abi::LOOKUP_ADD, shape(&on).unwrap())));
            assert!(ctx.t_set_shaped_field(&on, ctx.constant(0), &Value::int(3)));
            assert_eq!(kept(shape(&on).unwrap(), 0, 0), Some((abi::LOOKUP_SLOT, 0)));
            assert_eq!(ctx.raw_get(&on, ctx.constant(0)).unwrap().unwrap().as_index(), Some(3));
            assert!(ctx.t_set_shaped_field(&on, ctx.constant(1), &Value::int(4)) && shape(&on) != shape(&twin));

            for on in [&on, &twin] { assert!(ctx.t_set_shaped_field(on, &ctx.new_text("made up").unwrap(), &Value::int(1))); }
            let other = make();
            assert!(ctx.t_set_shaped_field(&other, ctx.constant(0), &Value::int(1)));
            assert!(ctx.t_set_shaped_field(&other, &ctx.new_text("made up").unwrap(), &Value::int(1)) && shape(&other) == shape(&twin));
            assert!(!ctx.t_set_shaped_field(&on, &entry_name(ctx, "made up"), &Value::int(1)));
            assert!(!ctx.t_set_shaped_field(&on, &Value::int(1), &Value::int(1)));
            on.with_table(|t| t.flags |= CLOSED);
            twin.with_table(|t| t.flags |= CLOSED);
            assert!(!ctx.t_set_shaped_field(&twin, ctx.constant(1), &Value::int(1)));
            assert!(ctx.raw_get(&twin, ctx.constant(1)).unwrap().is_none());
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn a_plain_field_goes_by_its_name_or_number() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["a", "b", "c"], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for i in 0..3 { ctx.raw_set(&object, ctx.constant(i).clone(), Value::int(i64::from(i))).unwrap(); }
            assert!(!ctx.t_remove_text_field(&object, &ctx.new_text("d").unwrap()));
            assert!(ctx.t_remove_text_field(&object, ctx.constant(1)) && !ctx.t_remove_text_field(&object, ctx.constant(1)));
            assert!(ctx.raw_get(&object, ctx.constant(1)).unwrap().is_none());
            assert_eq!(object.read_table(|t| t.fixed_fields().unwrap().1.len()), Some(2));

            let name = |n: f64| ctx.t_number_name(&object, &Value::num(n));
            for n in [-1.0, 0.5, 1e7, f64::NAN] { assert!(name(n).is_none()); }
            assert!(ctx.t_number_name(&ctx.new_table(Table::new(abi::MAP)).unwrap(), &Value::int(1)).is_none());
            for n in [0.0, 7.0, 9_999_999.0] {
                let key = name(n).unwrap();
                assert_eq!((ctx.display(&key, false).unwrap(), counted(&key)), (alloc::format!("{n}"), Some(n as u32)));
                assert!(ctx.t_set_text_field(&object, &key, &Value::num(n)) || ctx.raw_set(&object, key.clone(), Value::num(n)).is_ok());
                assert_eq!(ctx.t_index_field(&object, &Value::num(n)).unwrap().as_num(), Some(n));
                assert!(ctx.t_remove_text_field(&object, &key) && ctx.raw_get(&object, &key).unwrap().is_none());
            }
            for text in ["", "01", "-1", "1.0", " 1", "4294967295"] { assert_eq!(counted(&ctx.new_text(text).unwrap()), None); }

            object.with_table(|t| t.flags |= SEALED);
            assert!(!ctx.t_remove_text_field(&object, ctx.constant(0)));
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[test]
    fn plain_fields_are_those_enumeration_shows() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        with_names(rules, &["a", "longer name"], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let names = |on: &Value| ctx.t_plain_fields(on)
                .map(|fields| fields.unwrap().iter().map(|(k, _)| ctx.display(k, false).unwrap()).collect::<Vec<_>>());
            assert_eq!(names(&object), Some(Vec::new()));
            for i in 0..2 { ctx.raw_set(&object, ctx.constant(i).clone(), Value::int(4)).unwrap(); }
            ctx.raw_set(&object, ctx.new_text("made up").unwrap(), Value::int(5)).unwrap();
            assert_eq!(names(&object).unwrap(), ["a", "longer name", "made up"]);
            for n in ["7", "10", "007", "0", "4294967295"] { ctx.raw_set(&object, ctx.new_text(n).unwrap(), Value::int(6)).unwrap(); }
            assert_eq!(names(&object).unwrap(), ["0", "7", "10", "a", "longer name", "made up", "007", "4294967295"]);
            assert_eq!(names(&ctx.new_table(Table::new(abi::MAP)).unwrap()), None);
            assert_eq!(names(&Value::NIL), None);
            assert_eq!(ctx.pending.get(), 0);
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn maps_share_a_method_until_an_entry_takes_its_name() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::PROTOTYPE_FIELD).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS);
        let methods = [(abi::ON_MAP, 0, Intrinsic::MapGet as u32), (abi::ON_SET, 0, Intrinsic::MapHas as u32)];
        with_methods(rules, &["fetch"], &methods, |ctx| {
            let name = ctx.constant(0);
            let make = |kind| ctx.new_table(Table::new(kind)).unwrap();
            let token = |on: &Value| on.read_table(|t| t.direct.own_native).unwrap();
            let (a, b, set) = (make(abi::MAP), make(abi::MAP), make(abi::SET));
            for on in [&a, &b, &set] {
                assert!(ctx.t_library_for_site(0, on, name).is_some());
                assert_ne!(token(on), 0);
            }
            assert_eq!(token(&a), token(&b));
            assert_ne!(token(&a), token(&set));
            // Entries of other names come and go without a new lookup, and the map is not watched.
            let (shared, other) = (token(&a), ctx.new_text("another text").unwrap());
            for key in [Value::num(4.0), other] {
                ctx.t_quick_set(&a, &key, &Value::int(1)).unwrap();
                assert_eq!(token(&a), shared);
                assert_eq!(ctx.t_quick_remove(&a, &key), Some(true));
                assert_eq!(token(&a), shared);
            }
            assert_eq!(a.read_table(|t| t.flags & WATCHED), Some(0));
            let key = ctx.new_text("fetch").unwrap();
            ctx.t_quick_set(&a, &Value::num(4.0), &Value::int(1)).unwrap();
            ctx.t_quick_set(&a, &key, &Value::int(1)).unwrap();
            assert_eq!(token(&a), 0);
            assert!(ctx.t_library_for_site(0, &a, name).is_none());
            assert_eq!(token(&b), shared);
            assert_eq!(ctx.t_quick_remove(&a, &key), Some(true));
            assert!(ctx.t_library_for_site(0, &a, name).is_some());
            // A general store of any text takes it away too.
            ctx.raw_set(&a, key, Value::int(1)).unwrap();
            assert_eq!(token(&a), 0);
            assert!(ctx.t_library_for_site(0, &a, name).is_none());
        });
    }
}
