//! Keys with a hash and an equality of their own. A table can hold two callables for all its keys, and an
//! object key answers the `Hash` and `KeyEq` roles of its class. Tables without either keep the default rules.
use super::*;

/// The callables that hash and compare keys.
pub(super) struct Keying {
    hash: Value,
    equal: Value,
    /// The callables were given to a table and take no receiver.
    free: bool,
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
        if key.tag() != abi::REF || self.keying_enabled()
            || !matches!(key.table_kind(), Some(abi::OBJECT | abi::CLASS)) { return None; }
        let hash = super::super::arith::mix(key.word().bits);
        on.read_table(|t| {
            if t.kind != abi::MAP || !t.keys.is_nil() { return None; }
            let at = t.find(hash, |k| k.same(key))?;
            t.plain_entry_at(at, key).map(read)
        })?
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
