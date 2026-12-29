//! Set algebra and set-like protocol helpers.

use super::{canonicalize_map_key, coll_live_len};
use crate::builtins::collection_data::{CollectionData, CollectionKind};
use crate::builtins::{ab, arg, coll_ptr_kind, new_from_ctor};
use crate::interpreter::Interp;
use crate::value::{Object, Value};

/// A copy of the receiver Set's values, in their order. Errors if `this` isn't a Set.
fn set_copy(i: &mut Interp, this: &Value) -> Result<CollectionData, Value> {
    // Requires a real Set [[SetData]] slot — a Map (which shares the map_data table) is rejected.
    let p = coll_ptr_kind(i, this, Some("Set"))?;
    let mut copy = CollectionData::new(CollectionKind::Set);
    for (k, _) in i.map_data[&p].iter() {
        add(&mut copy, k.unpack());
    }
    Ok(copy)
}

/// Add `v` to a set, once (SameValueZero), as +0 when it is -0.
fn add(set: &mut CollectionData, v: Value) {
    let v = canonicalize_map_key(v);
    set.insert(v.clone(), v);
}

/// A fresh Set of `values`.
fn new_set(i: &mut Interp, values: CollectionData) -> Value {
    let obj =
        new_from_ctor(i, "Set").unwrap_or_else(|_| Object::new(i.extra_protos.get("Set").cloned()));
    i.give_entries(&obj, values.into());
    Value::Obj(obj)
}
/// GetSetRecord: a set-like `other` exposes a numeric `size`, and callable `has` and `keys`.
fn set_record(i: &mut Interp, other: &Value) -> Result<(Value, Value, f64), Value> {
    if !matches!(other, Value::Obj(_)) {
        return Err(i.make_error("TypeError", "argument is not an object"));
    }
    // GetSetRecord: size → ToNumber (NaN throws TypeError), ToIntegerOrInfinity (negative throws
    // RangeError); then `has` and `keys` must be callable.
    let size_v = ab(i.get_member(other, "size"))?;
    let size = ab(i.to_number(&size_v))?;
    if size.is_nan() {
        return Err(i.make_error("TypeError", "set-like size is NaN"));
    }
    let int_size = if size.is_infinite() {
        size
    } else {
        size.trunc()
    };
    if int_size < 0.0 {
        return Err(i.make_error("RangeError", "set-like size is negative"));
    }
    let has = ab(i.get_member(other, "has"))?;
    if !has.is_callable() {
        return Err(i.make_error("TypeError", "set-like has is not callable"));
    }
    let keys = ab(i.get_member(other, "keys"))?;
    if !keys.is_callable() {
        return Err(i.make_error("TypeError", "set-like keys is not callable"));
    }
    Ok((has, keys, int_size))
}
fn set_like_has(i: &mut Interp, has: &Value, other: &Value, v: &Value) -> Result<bool, Value> {
    let r = ab(i.call(has.clone(), other.clone(), std::slice::from_ref(v)))?;
    Ok(i.to_boolean(&r))
}
/// Open a set-like's keys iterator record: `(iterator, nextMethod)`.
fn set_like_open(i: &mut Interp, keys: &Value, other: &Value) -> Result<(Value, Value), Value> {
    let iter = ab(i.call(keys.clone(), other.clone(), &[]))?;
    let next = ab(i.get_member(&iter, "next"))?;
    if !next.is_callable() {
        return Err(i.make_error("TypeError", "set-like keys iterator has no next method"));
    }
    Ok((iter, next))
}

/// Step a set-like keys iterator: `Some(value)` or `None` when done. `-0` is canonicalized to `+0`.
fn set_like_next(i: &mut Interp, iter: &Value, next: &Value) -> Result<Option<Value>, Value> {
    let r = ab(i.call(next.clone(), iter.clone(), &[]))?;
    if !matches!(r, Value::Obj(_)) {
        return Err(i.make_error("TypeError", "iterator result is not an object"));
    }
    let done = ab(i.get_member(&r, "done"))?;
    if i.to_boolean(&done) {
        Ok(None)
    } else {
        Ok(Some(canonicalize_map_key(ab(i.get_member(&r, "value"))?)))
    }
}

fn set_like_keys(i: &mut Interp, keys: &Value, other: &Value) -> Result<Vec<Value>, Value> {
    // `keys` returns an iterator *record*: step its `next` directly rather than calling GetIterator
    // (the result need not be iterable itself).
    let iter = ab(i.call(keys.clone(), other.clone(), &[]))?;
    let next = ab(i.get_member(&iter, "next"))?;
    if !next.is_callable() {
        return Err(i.make_error("TypeError", "set-like keys iterator has no next method"));
    }
    let mut out = Vec::new();
    loop {
        let r = ab(i.call(next.clone(), iter.clone(), &[]))?;
        if !matches!(r, Value::Obj(_)) {
            return Err(i.make_error("TypeError", "iterator result is not an object"));
        }
        let done = ab(i.get_member(&r, "done"))?;
        if i.to_boolean(&done) {
            break;
        }
        out.push(ab(i.get_member(&r, "value"))?);
    }
    Ok(out)
}

/// SetDataHas against the LIVE backing data (skipping tombstones) — set-like callbacks may have
/// mutated the receiver since any snapshot was taken.
fn set_data_has(i: &Interp, ptr: usize, v: &Value) -> bool {
    match i.map_data.get(&ptr) {
        Some(entries) => entries.contains(v),
        None => false,
    }
}

pub(super) fn install_set_methods(it: &mut Interp) {
    let sp = it.extra_protos.get("Set").cloned().unwrap();
    it.def_method(&sp, "union", 1, |i, this, a| {
        // GetSetRecord (which may run `has`/`size`/`keys` getters that mutate this Set) happens
        // BEFORE the result is snapshotted from O.[[SetData]], per spec.
        coll_ptr_kind(i, &this, Some("Set"))?;
        let (_has, keys, _size) = set_record(i, &arg(a, 0))?;
        // GetKeysIterator (keys() call + `next` get) precedes the [[SetData]] copy, so mutations
        // those getters make to the receiver are visible in the result.
        let (iter, next) = set_like_open(i, &keys, &arg(a, 0))?;
        let mut out = set_copy(i, &this)?;
        while let Some(k) = set_like_next(i, &iter, &next)? {
            add(&mut out, k);
        }
        Ok(new_set(i, out))
    });
    it.def_method(&sp, "intersection", 1, |i, this, a| {
        let ptr = coll_ptr_kind(i, &this, Some("Set"))?;
        let (has, keys, other_size) = set_record(i, &arg(a, 0))?;
        let mut out = CollectionData::new(CollectionKind::Set);
        if (coll_live_len(i, ptr) as f64) <= other_size {
            // Walk this Set LIVE by index, probing the other's `has` — the callback may delete
            // and re-append entries, and the walk observes that (appended entries are visited).
            let mut idx = 0u64;
            loop {
                let entry = i
                    .map_data
                    .get(&ptr)
                    .and_then(|e| e.next(&mut idx).map(|(k, v)| (k.unpack(), v.unpack())));
                let (k, _) = match entry {
                    Some(kv) => kv,
                    None => break,
                };
                if set_like_has(i, &has, &arg(a, 0), &k)? {
                    add(&mut out, k);
                }
            }
        } else {
            // Iterate the other's keys, probing this Set's LIVE data (no `has` calls on the other).
            let (iter, next) = set_like_open(i, &keys, &arg(a, 0))?;
            while let Some(k) = set_like_next(i, &iter, &next)? {
                if set_data_has(i, ptr, &k) {
                    add(&mut out, k);
                }
            }
        }
        Ok(new_set(i, out))
    });
    it.def_method(&sp, "difference", 1, |i, this, a| {
        coll_ptr_kind(i, &this, Some("Set"))?;
        let (has, keys, other_size) = set_record(i, &arg(a, 0))?;
        let mut out = set_copy(i, &this)?;
        if (out.len() as f64) <= other_size {
            // Iterate this Set, dropping elements the other's `has` reports.
            let values: Vec<Value> = out.iter().map(|(k, _)| k.unpack()).collect();
            for v in values {
                if set_like_has(i, &has, &arg(a, 0), &v)? {
                    out.remove(&v);
                }
            }
        } else {
            // Start from this Set and remove each of the other's keys.
            for k in set_like_keys(i, &keys, &arg(a, 0))? {
                out.remove(&k);
            }
        }
        Ok(new_set(i, out))
    });
    it.def_method(&sp, "symmetricDifference", 1, |i, this, a| {
        let ptr = coll_ptr_kind(i, &this, Some("Set"))?;
        let (_has, keys, _size) = set_record(i, &arg(a, 0))?;
        // GetKeysIterator precedes the [[SetData]] copy. For each key of `other`: present in the
        // LIVE receiver → remove it from the result (in both); absent → append if not already in
        // the result (only in other).
        let (iter, next) = set_like_open(i, &keys, &arg(a, 0))?;
        let mut out = set_copy(i, &this)?;
        while let Some(k) = set_like_next(i, &iter, &next)? {
            if set_data_has(i, ptr, &k) {
                out.remove(&k);
            } else {
                add(&mut out, k);
            }
        }
        Ok(new_set(i, out))
    });
    it.def_method(&sp, "isSubsetOf", 1, |i, this, a| {
        let ptr = coll_ptr_kind(i, &this, Some("Set"))?;
        let (has, _keys, other_size) = set_record(i, &arg(a, 0))?;
        // A larger set cannot be a subset; otherwise every element must be in the other. The
        // receiver's data is walked LIVE by index (the `has` callback may delete entries).
        if (coll_live_len(i, ptr) as f64) > other_size {
            return Ok(Value::Bool(false));
        }
        let mut idx = 0u64;
        loop {
            let entry = i
                .map_data
                .get(&ptr)
                .and_then(|e| e.next(&mut idx).map(|(k, v)| (k.unpack(), v.unpack())));
            let (k, _) = match entry {
                Some(kv) => kv,
                None => break,
            };
            if !set_like_has(i, &has, &arg(a, 0), &k)? {
                return Ok(Value::Bool(false));
            }
        }
        Ok(Value::Bool(true))
    });
    it.def_method(&sp, "isSupersetOf", 1, |i, this, a| {
        let ptr = coll_ptr_kind(i, &this, Some("Set"))?;
        let (_has, keys, other_size) = set_record(i, &arg(a, 0))?;
        // A smaller set cannot be a superset; otherwise every other key must be in this. The
        // other's keys are iterated lazily against the LIVE receiver data (the iterator may add
        // entries), closing the iterator if a missing key exits early.
        if (coll_live_len(i, ptr) as f64) < other_size {
            return Ok(Value::Bool(false));
        }
        let (iter, next) = set_like_open(i, &keys, &arg(a, 0))?;
        while let Some(k) = set_like_next(i, &iter, &next)? {
            if !set_data_has(i, ptr, &k) {
                ab(i.iterator_close_normal(&iter))?;
                return Ok(Value::Bool(false));
            }
        }
        Ok(Value::Bool(true))
    });
    it.def_method(&sp, "isDisjointFrom", 1, |i, this, a| {
        let ptr = coll_ptr_kind(i, &this, Some("Set"))?;
        let (has, keys, other_size) = set_record(i, &arg(a, 0))?;
        if (coll_live_len(i, ptr) as f64) <= other_size {
            // Walk this Set LIVE by index (the `has` callback may mutate it), probing the other.
            let mut idx = 0u64;
            loop {
                let entry = i
                    .map_data
                    .get(&ptr)
                    .and_then(|e| e.next(&mut idx).map(|(k, v)| (k.unpack(), v.unpack())));
                let (k, _) = match entry {
                    Some(kv) => kv,
                    None => break,
                };
                if set_like_has(i, &has, &arg(a, 0), &k)? {
                    return Ok(Value::Bool(false));
                }
            }
        } else {
            // Iterate the other's keys lazily, probing this Set LIVE; close the iterator on early exit.
            let (iter, next) = set_like_open(i, &keys, &arg(a, 0))?;
            while let Some(k) = set_like_next(i, &iter, &next)? {
                if set_data_has(i, ptr, &k) {
                    ab(i.iterator_close_normal(&iter))?;
                    return Ok(Value::Bool(false));
                }
            }
        }
        Ok(Value::Bool(true))
    });
}
